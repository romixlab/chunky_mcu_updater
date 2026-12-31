//! Plans of updates in place, kept on disk under the hash of their image, so that a new host process goes on where the
//! last one stopped without reading the manifest again (BOOT-6).
//!
//! A plan holds the changed parts of the firmware, as the image file does, and no key. What is read back is checked
//! against the image before it is used; anything that does not fit counts as no plan.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use chunky::descriptor::{DESCRIPTOR_LEN, ImageDescriptor, split_descriptor};
use chunky::geometry::FlashGeometry;
use chunky::plan::{PLAN_HEADER_LEN, read_header_fixed};
use chunky_server::image::read_descriptor_unverified;
use chunky_server::keys::to_hex;
use chunky_server::planner::PlanStep;
use chunky_server::{ImageMeta, Plan, Signer, build_image};
use sha2::{Digest, Sha256};

use crate::update::SealFor;

/// Plans kept at most; the oldest goes first.
const KEPT_MAX: usize = 32;

/// Extension of a kept plan.
const EXTENSION: &str = "plan";

/// A folder of kept plans.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanStore {
    dir: PathBuf,
}

impl PlanStore {
    /// The store in `dir`, which is made when the first plan is kept.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Keeps `plan` for `image`, in place of the one before.
    pub fn keep(&self, image: &[u8], plan: &Plan) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let path = self.path(image);
        let partial = path.with_extension(format!("tmp{}", std::process::id()));
        fs::write(&partial, plan.encode())?;
        fs::rename(&partial, &path)?;
        self.prune()
    }

    /// The plan kept for `image`, when it reads and writes nothing else than `image`.
    pub fn load(&self, image: &[u8], geometry: &FlashGeometry) -> Option<Plan> {
        let bytes = read_up_to(&self.path(image), Plan::encoded_len_max(geometry)).ok()?;
        let plan = Plan::decode(&bytes, geometry)
            .inspect_err(|e| tracing::warn!("a kept plan is not used: {e}"))
            .ok()?;
        let descriptor: &[u8; DESCRIPTOR_LEN] = image.last_chunk()?;
        let chunk = geometry.chunk as usize;
        let fits = plan.header.descriptor == split_descriptor(descriptor)
            && plan.steps.iter().all(|step| match step {
                PlanStep::Erase { block } => u32::from(*block) < geometry.blocks(),
                PlanStep::Copy { .. } => false,
                PlanStep::Write { dst, data, .. } => {
                    let at = usize::from(*dst) * chunk;
                    image.get(at..at + chunk) == Some(&data[..])
                }
            });
        fits.then_some(plan)
    }

    /// Drops the plan of `image`, if there is one.
    pub fn forget(&self, image: &[u8]) {
        match fs::remove_file(self.path(image)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => tracing::warn!("a kept plan stays: {e}"),
            _ => {}
        }
    }

    /// The image of an unfinished update with this `payload`: sealed as a kept plan says, with the highest version
    /// when there are several. `meta` leaves out the plans that differ from what it gives.
    ///
    /// A device without a valid application cannot say which version and product it had, so a repeated command would
    /// seal another image than the one it stopped at.
    pub fn unfinished(
        &self,
        payload: &[u8],
        geometry: &FlashGeometry,
        meta: SealFor,
        signer: &Signer,
    ) -> Option<Vec<u8>> {
        let asked = |given: Option<u32>, kept: u32| given.is_none_or(|given| given == kept);
        self.targets()
            .into_iter()
            .filter(|kept| {
                kept.geometry_id == geometry.id()
                    && kept.scheme == signer.trust().scheme()
                    && asked(meta.product_id, kept.product_id)
                    && asked(meta.version, kept.version)
                    && asked(meta.security_counter, kept.security_counter)
            })
            .filter_map(|kept| {
                let meta = ImageMeta {
                    product_id: kept.product_id,
                    version: kept.version,
                    security_counter: kept.security_counter,
                };
                let image = build_image(payload, geometry, &meta, signer).ok()?;
                // the file is named after the whole image, its seal included
                self.path(&image).is_file().then_some((kept.version, image))
            })
            .max_by_key(|(version, _)| *version)
            .map(|(_, image)| image)
    }

    /// What the kept plans lead to.
    fn targets(&self) -> Vec<ImageDescriptor> {
        let read = |path: PathBuf| {
            let mut header = [0; PLAN_HEADER_LEN];
            fs::File::open(path).ok()?.read_exact(&mut header).ok()?;
            let sealed = read_header_fixed(&header).ok()?.descriptor;
            let mut raw = [0; DESCRIPTOR_LEN];
            let (body, seal) = raw.split_at_mut(sealed.body.len());
            body.copy_from_slice(&sealed.body);
            seal.copy_from_slice(&sealed.seal);
            read_descriptor_unverified(&raw).ok()
        };
        self.files().unwrap_or_default().into_iter().filter_map(read).collect()
    }

    fn files(&self) -> io::Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == EXTENSION) {
                files.push(path);
            }
        }
        Ok(files)
    }

    /// Drops the oldest plans past [`KEPT_MAX`].
    fn prune(&self) -> io::Result<()> {
        let mut files = Vec::new();
        for path in self.files()? {
            files.push((fs::metadata(&path)?.modified()?, path));
        }
        files.sort();
        let surplus = files.len().saturating_sub(KEPT_MAX);
        for (_, path) in files.drain(..surplus) {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn path(&self, image: &[u8]) -> PathBuf {
        let name = to_hex(&Sha256::digest(image));
        self.dir.join(name).with_extension(EXTENSION)
    }
}

/// The file at `path`, refused when it is longer than `len_max` bytes.
fn read_up_to(path: &Path, len_max: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(len_max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > len_max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "longer than any plan of this layout",
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chunky::chips::STM32G0B1CE_IN_PLACE;
    use chunky::manifest::{ChunkState, manifest_header};
    use chunky_server::{Manifest, MemStore, Policy, Release, plan};

    const GEOMETRY: &FlashGeometry = &STM32G0B1CE_IN_PLACE;

    fn signer() -> Signer {
        Signer::from_seed(&[0x42; 32])
    }

    fn image(version: u32) -> Vec<u8> {
        let meta = ImageMeta {
            product_id: 7,
            version,
            security_counter: 1,
        };
        build_image(&[0x5A; 5000], GEOMETRY, &meta, &signer()).unwrap()
    }

    /// The plan of `image` for a blank slot.
    fn plan_of(image: &[u8]) -> Plan {
        let mut store = MemStore::default();
        let release = Release::add(image, GEOMETRY, &mut store).unwrap();
        let blank = vec![ChunkState::Blank; GEOMETRY.chunks() as usize];
        let manifest = Manifest {
            header: manifest_header(GEOMETRY, signer().trust().scheme()),
            active: blank.clone(),
            dfu: blank,
        };
        plan(GEOMETRY, &manifest, &release, &store, &Policy::default()).unwrap()
    }

    #[test]
    fn a_plan_is_kept_until_it_is_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let plans = PlanStore::new(dir.path().join("plans"));
        let (image, other) = (image(2), image(3));
        assert_eq!(plans.load(&image, GEOMETRY), None);
        plans.keep(&image, &plan_of(&image)).unwrap();
        assert_eq!(
            plans.load(&image, GEOMETRY).map(|plan| plan.steps),
            Some(plan_of(&image).steps)
        );
        assert_eq!(plans.load(&other, GEOMETRY), None);
        plans.forget(&image);
        plans.forget(&image);
        assert_eq!(plans.load(&image, GEOMETRY), None);
    }

    #[test]
    fn a_plan_that_does_not_fit_its_image_is_no_plan() {
        let dir = tempfile::tempdir().unwrap();
        let plans = PlanStore::new(dir.path());
        let (image, other) = (image(2), image(3));
        plans.keep(&image, &plan_of(&other)).unwrap();
        assert_eq!(plans.load(&image, GEOMETRY), None, "the plan of another image");
        let encoded = plan_of(&image).encode();
        for damaged in [&b""[..], &encoded[..200], &[0xA5; 4096]] {
            fs::write(plans.path(&image), damaged).unwrap();
            assert_eq!(plans.load(&image, GEOMETRY), None);
        }
        let endless = vec![0; Plan::encoded_len_max(GEOMETRY) + 1];
        fs::write(plans.path(&image), endless).unwrap();
        assert_eq!(plans.load(&image, GEOMETRY), None);
    }

    #[test]
    fn an_unfinished_update_gives_its_image_back() {
        let dir = tempfile::tempdir().unwrap();
        let plans = PlanStore::new(dir.path());
        let payload = [0x5A; 5000];
        let unfinished = |payload: &[u8], meta| plans.unfinished(payload, GEOMETRY, meta, &signer());
        assert_eq!(unfinished(&payload, SealFor::default()), None);
        for version in [2, 9, 3] {
            plans.keep(&image(version), &plan_of(&image(version))).unwrap();
        }
        assert_eq!(unfinished(&payload, SealFor::default()), Some(image(9)));
        let third = SealFor {
            version: Some(3),
            ..SealFor::default()
        };
        assert_eq!(unfinished(&payload, third), Some(image(3)));
        assert_eq!(unfinished(&[0x5B; 5000], SealFor::default()), None, "another payload");
    }

    #[test]
    fn the_oldest_plans_go_first() {
        let dir = tempfile::tempdir().unwrap();
        let plans = PlanStore::new(dir.path());
        for i in 0..KEPT_MAX + 3 {
            fs::write(dir.path().join(format!("{i}.plan")), b"old").unwrap();
        }
        plans.keep(&image(2), &plan_of(&image(2))).unwrap();
        assert_eq!(plans.files().unwrap().len(), KEPT_MAX);
    }
}
