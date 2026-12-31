//! The planner: a device manifest and a target release in, a plan out.
//!
//! Per erase block of the destination:
//!
//! 1. Every chunk already right: no step.
//! 2. Every wrong chunk is blank on the device, and blank chunks are trusted: program just those.
//! 3. Otherwise: erase the block and program every chunk of it that is not blank in the target.
//!
//! A chunk is programmed by COPY when the running image holds the same bytes anywhere (zero bytes on the wire),
//! else by WRITE. COPY sources are only ever in ACTIVE, which no step can write, so the order of steps cannot
//! invalidate a source.
//!
//! In place there is one slot, and every step writes the running image (SPEC §8.4). Rule 2 and COPY are off: every
//! block that is programmed is erased first, and every chunk of it is a WRITE. The descriptor lies in the last chunk
//! and steps go upwards, so it is programmed last.

use std::collections::HashMap;
use std::io;

use chunky::descriptor::{DESCRIPTOR_LEN, ImageDescriptor, split_descriptor};
use chunky::geometry::FlashGeometry;
use chunky::manifest::ChunkState;
use chunky::plan::{PLAN_HEADER_LEN, PlanError, PlanHeader, Step, StepView, read_header_fixed, read_step, step_len};
use chunky::{ChunkHash, ImageError};
use chunky_format::{FORMAT, List, PLAN_MAGIC};

use crate::image::read_descriptor_unverified;

use crate::manifest::Manifest;
use crate::store::BlobStore;

/// A released image, as the planner needs it: its descriptor and the state of every chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// The image's descriptor, as it lies at the end of the image.
    pub descriptor: [u8; DESCRIPTOR_LEN],
    /// Hash or blank, per chunk.
    pub chunks: Vec<ChunkState>,
}

impl Release {
    /// Registers `image` (a full ACTIVE partition): stores its chunks and returns the release.
    pub fn add(image: &[u8], geometry: &FlashGeometry, store: &mut impl BlobStore) -> Result<Self, PlanningError> {
        if image.len() != geometry.active.len as usize {
            return Err(PlanningError::BadImage(ImageError::BadLength));
        }
        let descriptor: [u8; DESCRIPTOR_LEN] = *image.last_chunk().expect("the image is longer than a descriptor");
        let parsed = read_descriptor_unverified(&descriptor).map_err(PlanningError::BadImage)?;
        if parsed.geometry_id != geometry.id() {
            return Err(PlanningError::GeometryMismatch);
        }
        let mut chunks = Vec::new();
        for data in image.chunks(geometry.chunk as usize) {
            let state = ChunkState::of(data);
            if state != ChunkState::Blank {
                store.put(data).map_err(PlanningError::Store)?;
            }
            chunks.push(state);
        }
        Ok(Self { descriptor, chunks })
    }

    /// Digest of the slot manifest of a device running this release (`chunky::manifest::slot_digest`): when a
    /// device reports it for its ACTIVE slot, it runs exactly this release and its manifest need not be read.
    pub fn manifest_digest(&self, geometry: &FlashGeometry) -> [u8; 8] {
        let header = chunky::manifest::manifest_header(geometry, self.info().scheme);
        chunky::manifest::slot_digest(&header, self.chunks.iter().copied())
    }

    /// The descriptor's fields (its seal is the device's to check).
    pub fn info(&self) -> ImageDescriptor {
        read_descriptor_unverified(&self.descriptor).expect("a release holds a descriptor that read when it was added")
    }
}

/// Choices the planner makes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    /// Program chunks the device reports blank without erasing their block first. `None` picks by geometry:
    /// yes where a chunk is smaller than an erase unit (that is what makes a resume cheap there), no where a
    /// chunk is an erase unit (an erase cut by power loss can read blank and still be marginal; erasing again
    /// costs nothing on the wire). In place never, whatever is asked for here.
    pub trust_blank: Option<bool>,
}

/// Something the operator must see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Warning {
    /// The device accepts images without a signature: anyone who can talk to it can replace its firmware.
    UnsignedDevice,
}

/// What a plan costs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlanStats {
    /// Chunks left as they are.
    pub skipped: u32,
    /// Chunks copied from the running image.
    pub copied: u32,
    /// Chunks sent over the wire.
    pub written: u32,
    /// Erase blocks erased.
    pub erased_blocks: u32,
    /// Size of the encoded plan.
    pub wire_bytes: usize,
    /// Size of the full image, for comparison.
    pub image_bytes: usize,
}

/// Why no plan was made.
#[derive(Debug)]
pub enum PlanningError {
    /// Device and release are for different flash layouts (`GEOMETRY_MISMATCH`).
    GeometryMismatch,
    /// The release is sealed in a way the device does not accept.
    SchemeMismatch,
    /// The manifest does not fit the geometry (in place: its halves, both the one slot, differ).
    BadManifest,
    /// The image is not a chunky image.
    BadImage(ImageError),
    /// The store lacks a chunk of the release.
    MissingBlob(ChunkHash),
    /// The store failed.
    Store(io::Error),
}

impl std::fmt::Display for PlanningError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlanningError::GeometryMismatch => {
                write!(f, "GEOMETRY_MISMATCH: device and release have different flash layouts")
            }
            PlanningError::SchemeMismatch => write!(f, "the release is sealed in a way the device does not accept"),
            PlanningError::BadManifest => write!(f, "the manifest does not fit the geometry"),
            PlanningError::BadImage(e) => write!(f, "not a chunky image: {e:?}"),
            PlanningError::MissingBlob(hash) => write!(f, "the store lacks chunk {hash:02x?}"),
            PlanningError::Store(e) => write!(f, "blob store: {e}"),
        }
    }
}

impl std::error::Error for PlanningError {}

/// One step of a plan, a WRITE holding its chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanStep {
    /// Erase one erase block of DFU.
    Erase {
        /// Erase block index.
        block: u16,
    },
    /// Copy one chunk of the running image into DFU.
    Copy {
        /// Chunk of DFU.
        dst: u16,
        /// Chunk of ACTIVE.
        src: u16,
        /// Hash the source must have.
        hash: ChunkHash,
    },
    /// Program one chunk of DFU with `data`.
    Write {
        /// Chunk of DFU.
        dst: u16,
        /// Hash of `data`.
        hash: ChunkHash,
        /// The chunk.
        data: Vec<u8>,
    },
}

impl PlanStep {
    /// The step as `chunky_format` writes it.
    pub fn wire(&self) -> Step<'_> {
        match self {
            PlanStep::Erase { block } => Step::Erase { block: *block },
            PlanStep::Copy { dst, src, hash } => Step::Copy {
                dst: *dst,
                src: *src,
                hash: hash.0,
            },
            PlanStep::Write { dst, hash, data } => Step::Write {
                dst: *dst,
                data: List::new(data),
                hash: hash.0,
            },
        }
    }

    /// Wire form.
    pub fn encode(&self) -> Vec<u8> {
        let step = self.wire();
        let mut out = vec![0; step.head_tail_len()];
        step.to_head_tail(&mut out).expect("the buffer is the step's length");
        out
    }
}

/// A plan, ready to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The header.
    pub header: PlanHeader,
    /// The steps.
    pub steps: Vec<PlanStep>,
    /// What it costs.
    pub stats: PlanStats,
    /// What the operator must see.
    pub warnings: Vec<Warning>,
}

impl Plan {
    /// Wire form.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![0; PLAN_HEADER_LEN];
        self.header
            .to_fixed(&mut out)
            .expect("the buffer is the header's length");
        for step in &self.steps {
            out.extend_from_slice(&step.encode());
        }
        out
    }
}

/// Why bytes are not a plan for a layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanReadError {
    /// The header or a step does not read.
    Format(PlanError),
    /// It is for another flash layout.
    GeometryMismatch,
    /// The steps are not as many, or not as long, as the header says.
    Length,
    /// A WRITE does not hold one chunk with the hash it names.
    BadData {
        /// The step.
        step: usize,
    },
}

impl std::fmt::Display for PlanReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlanReadError::Format(e) => write!(f, "not a plan: {e:?}"),
            PlanReadError::GeometryMismatch => write!(f, "the plan is for another flash layout"),
            PlanReadError::Length => write!(f, "the plan is not as long as its header says"),
            PlanReadError::BadData { step } => write!(f, "step {step} does not hold the chunk it names"),
        }
    }
}

impl std::error::Error for PlanReadError {}

impl From<PlanError> for PlanReadError {
    fn from(e: PlanError) -> Self {
        PlanReadError::Format(e)
    }
}

impl Plan {
    /// Longest plan for `geometry`: every block erased and every chunk written.
    pub fn encoded_len_max(geometry: &FlashGeometry) -> usize {
        let erases = geometry.blocks() as usize * (1 + Step::ERASE_HEAD_LEN);
        let writes = geometry.chunks() as usize * (1 + Step::WRITE_HEAD_LEN + geometry.chunk as usize);
        PLAN_HEADER_LEN + erases + writes
    }

    /// Reads what [`Plan::encode`] wrote, for a host that kept a plan. The seal of the image is not checked here, and
    /// there are no warnings: they were shown when the plan was made.
    pub fn decode(bytes: &[u8], geometry: &FlashGeometry) -> Result<Self, PlanReadError> {
        let header = read_header_fixed(bytes)?;
        if header.geometry_id != geometry.id() {
            return Err(PlanReadError::GeometryMismatch);
        }
        let mut rest = bytes.get(PLAN_HEADER_LEN..).ok_or(PlanReadError::Length)?;
        if rest.len() != header.body_len as usize {
            return Err(PlanReadError::Length);
        }
        let mut stats = PlanStats {
            wire_bytes: bytes.len(),
            image_bytes: geometry.active.len as usize,
            ..PlanStats::default()
        };
        let mut steps = Vec::new();
        while !rest.is_empty() {
            let view = read_step(rest)?;
            steps.push(match &view {
                StepView::Erase(erase) => {
                    stats.erased_blocks += 1;
                    PlanStep::Erase { block: erase.block() }
                }
                StepView::Copy(copy) => {
                    stats.copied += 1;
                    PlanStep::Copy {
                        dst: copy.dst(),
                        src: copy.src(),
                        hash: ChunkHash(copy.hash()),
                    }
                }
                StepView::Write(write) => {
                    let data = write.data().as_bytes();
                    let hash = ChunkHash(write.hash());
                    if data.len() != geometry.chunk as usize || ChunkHash::of(data) != hash {
                        return Err(PlanReadError::BadData { step: steps.len() });
                    }
                    stats.written += 1;
                    PlanStep::Write {
                        dst: write.dst(),
                        hash,
                        data: data.to_vec(),
                    }
                }
            });
            rest = rest.get(step_len(&view)..).ok_or(PlanReadError::Length)?;
        }
        if steps.len() != header.step_count as usize {
            return Err(PlanReadError::Length);
        }
        stats.skipped = geometry.chunks().saturating_sub(stats.copied + stats.written);
        Ok(Self {
            header,
            steps,
            stats,
            warnings: Vec::new(),
        })
    }
}

/// Plans the update of the device behind `manifest` to `release`.
pub fn plan(
    geometry: &FlashGeometry,
    manifest: &Manifest,
    release: &Release,
    store: &impl BlobStore,
    policy: &Policy,
) -> Result<Plan, PlanningError> {
    let info = release.info();
    if manifest.header.geometry_id != geometry.id() || info.geometry_id != geometry.id() {
        return Err(PlanningError::GeometryMismatch);
    }
    let chunks = geometry.chunks() as usize;
    if manifest.active.len() != chunks || manifest.dfu.len() != chunks || release.chunks.len() != chunks {
        return Err(PlanningError::BadManifest);
    }
    let in_place = geometry.in_place();
    if in_place && manifest.active != manifest.dfu {
        return Err(PlanningError::BadManifest);
    }
    if manifest.header.scheme != info.scheme {
        return Err(PlanningError::SchemeMismatch);
    }
    let trust_blank = !in_place && policy.trust_blank.unwrap_or(geometry.chunk < geometry.erase);

    let mut sources: HashMap<ChunkHash, u16> = HashMap::new();
    for (index, state) in manifest.active.iter().enumerate() {
        if let ChunkState::Hash(hash) = state {
            sources.entry(*hash).or_insert(index as u16);
        }
    }

    let mut steps = Vec::new();
    let mut stats = PlanStats {
        image_bytes: geometry.active.len as usize,
        ..PlanStats::default()
    };
    let mut program = |index: usize, steps: &mut Vec<PlanStep>| -> Result<(), PlanningError> {
        let ChunkState::Hash(hash) = release.chunks[index] else {
            return Ok(());
        };
        let dst = index as u16;
        let source = if in_place {
            None
        } else if manifest.active[index] == ChunkState::Hash(hash) {
            Some(dst)
        } else {
            sources.get(&hash).copied()
        };
        match source {
            Some(src) => {
                steps.push(PlanStep::Copy { dst, src, hash });
                stats.copied += 1;
            }
            None => {
                let data = store
                    .get(&hash)
                    .map_err(PlanningError::Store)?
                    .ok_or(PlanningError::MissingBlob(hash))?;
                steps.push(PlanStep::Write { dst, hash, data });
                stats.written += 1;
            }
        }
        Ok(())
    };

    let per_block = geometry.chunks_per_block() as usize;
    for block in 0..geometry.blocks() as usize {
        let range = block * per_block..(block + 1) * per_block;
        let wrong: Vec<usize> = range
            .clone()
            .filter(|&c| manifest.dfu[c] != release.chunks[c])
            .collect();
        if wrong.is_empty() {
            continue;
        }
        let all_blank = wrong.iter().all(|&c| manifest.dfu[c] == ChunkState::Blank);
        if all_blank && trust_blank {
            for &index in &wrong {
                program(index, &mut steps)?;
            }
        } else {
            steps.push(PlanStep::Erase { block: block as u16 });
            stats.erased_blocks += 1;
            for index in range {
                program(index, &mut steps)?;
            }
        }
    }

    stats.skipped = chunks as u32 - stats.copied - stats.written;
    let body_len: usize = steps.iter().map(|step| step.wire().head_tail_len()).sum();
    stats.wire_bytes = PLAN_HEADER_LEN + body_len;
    let mut warnings = Vec::new();
    if manifest.unsigned() {
        warnings.push(Warning::UnsignedDevice);
    }
    Ok(Plan {
        header: PlanHeader {
            magic: PLAN_MAGIC,
            format: FORMAT,
            geometry_id: geometry.id(),
            step_count: steps.len() as u32,
            body_len: body_len as u32,
            descriptor: split_descriptor(&release.descriptor),
        },
        steps,
        stats,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ImageMeta, MemStore, Signer, build_image};
    use chunky::chips::STM32G0B1CE_IN_PLACE;
    use chunky::manifest::manifest_header;

    /// The plan of a small image for a blank slot.
    fn sample() -> Plan {
        let geometry = &STM32G0B1CE_IN_PLACE;
        let meta = ImageMeta {
            product_id: 1,
            version: 2,
            security_counter: 0,
        };
        let signer = Signer::Unsigned;
        let image = build_image(&[0x5A; 5000], geometry, &meta, &signer).unwrap();
        let mut store = MemStore::default();
        let release = Release::add(&image, geometry, &mut store).unwrap();
        let blank = vec![ChunkState::Blank; geometry.chunks() as usize];
        let manifest = Manifest {
            header: manifest_header(geometry, signer.trust().scheme()),
            active: blank.clone(),
            dfu: blank,
        };
        plan(geometry, &manifest, &release, &store, &Policy::default()).unwrap()
    }

    #[test]
    fn a_plan_reads_back() {
        let plan = sample();
        let encoded = plan.encode();
        assert!(encoded.len() <= Plan::encoded_len_max(&STM32G0B1CE_IN_PLACE));
        let read = Plan::decode(&encoded, &STM32G0B1CE_IN_PLACE).unwrap();
        assert_eq!(
            (read.header, &read.steps, read.stats),
            (plan.header, &plan.steps, plan.stats)
        );
    }

    #[test]
    fn a_damaged_plan_is_refused() {
        let encoded = sample().encode();
        let geometry = &STM32G0B1CE_IN_PLACE;
        for len in (0..PLAN_HEADER_LEN + 40).chain([encoded.len() - 1]) {
            assert!(Plan::decode(&encoded[..len], geometry).is_err(), "cut to {len} bytes");
        }
        let longer = [&encoded[..], &[0]].concat();
        assert_eq!(Plan::decode(&longer, geometry), Err(PlanReadError::Length));
        // a byte of a chunk
        let mut flipped = encoded.clone();
        flipped[PLAN_HEADER_LEN + 100] ^= 1;
        assert_eq!(
            Plan::decode(&flipped, geometry),
            Err(PlanReadError::BadData { step: 1 })
        );
        let other = &chunky::chips::STM32G0B1RE;
        assert_eq!(Plan::decode(&encoded, other), Err(PlanReadError::GeometryMismatch));
    }
}
