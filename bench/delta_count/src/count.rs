//! From an ELF to a flash image, and from two images to the pages and chunks an update has to write.

use std::collections::HashSet;

use object::Endianness;
use object::elf::PT_LOAD;
use object::read::elf::{ElfFile32, ProgramHeader};

/// Start of the flash of the STM32G0B1.
const FLASH_AT: u32 = 0x0800_0000;
/// The STM32G0B1CE has 512 KB.
const FLASH_LEN_MAX: usize = 512 * 1024;
/// Erase unit of the STM32G0B1.
pub(crate) const PAGE: usize = 2048;
/// Chunk that chunky hashes.
const CHUNK: usize = 1024;
/// Erased flash.
const ERASED: u8 = 0xff;

/// The bytes a probe would program, from the start of flash to the last loaded byte, gaps erased.
pub(crate) fn flash_image(elf: &[u8]) -> Result<Vec<u8>, String> {
    let file = ElfFile32::<Endianness>::parse(elf).map_err(|e| format!("not a 32-bit ELF: {e}"))?;
    let endian = file.endian();
    let mut image = Vec::new();
    for ph in file.elf_program_headers() {
        let size = ph.p_filesz(endian) as usize;
        if ph.p_type(endian) != PT_LOAD || size == 0 {
            continue;
        }
        let at = ph.p_paddr(endian);
        let Some(start) = at.checked_sub(FLASH_AT).map(|o| o as usize) else {
            continue;
        };
        if start >= FLASH_LEN_MAX {
            continue;
        }
        let end = start
            .checked_add(size)
            .filter(|end| *end <= FLASH_LEN_MAX)
            .ok_or_else(|| format!("segment {at:#010x}+{size} ends past the flash"))?;
        let data = ph
            .data(endian, elf)
            .map_err(|()| format!("segment {at:#010x} lies outside the file"))?;
        if image.len() < end {
            image.resize(end, ERASED);
        }
        image
            .get_mut(start..end)
            .ok_or_else(|| "segment outside the image".to_string())?
            .copy_from_slice(data);
    }
    if image.is_empty() {
        return Err("nothing is loaded into flash".into());
    }
    Ok(image)
}

/// What an update from one image to another has to write.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Delta {
    /// Pages the new image occupies: what a full rewrite erases and programs.
    pub(crate) pages: usize,
    /// Pages that differ at the same address: what an update in place erases and programs.
    pub(crate) pages_changed: usize,
    /// Chunks that differ at the same address.
    pub(crate) chunks_changed: usize,
    /// Bytes of the changed pages, up to the end of the new image: what an update in place sends.
    pub(crate) bytes_in_place: usize,
    /// Bytes of the chunks whose content the old image holds nowhere: what an A/B update with COPY sends.
    pub(crate) bytes_with_copy: usize,
}

/// `len` bytes of `image` from `at`, erased past its end.
fn block(image: &[u8], at: usize, len: usize) -> Vec<u8> {
    let mut out: Vec<u8> = image.iter().skip(at).take(len).copied().collect();
    out.resize(len, ERASED);
    out
}

/// Counts what has to be written to turn `old` into `new`. Old bytes past the end of `new` are left in place.
pub(crate) fn delta(old: &[u8], new: &[u8]) -> Delta {
    let mut out = Delta {
        pages: new.len().div_ceil(PAGE),
        ..Delta::default()
    };
    for at in (0..new.len()).step_by(PAGE) {
        if block(old, at, PAGE) != block(new, at, PAGE) {
            out.pages_changed += 1;
            out.bytes_in_place += PAGE.min(new.len() - at);
        }
    }
    let known: HashSet<Vec<u8>> = (0..old.len()).step_by(CHUNK).map(|at| block(old, at, CHUNK)).collect();
    for at in (0..new.len()).step_by(CHUNK) {
        let chunk = block(new, at, CHUNK);
        if block(old, at, CHUNK) != chunk {
            out.chunks_changed += 1;
        }
        if !known.contains(&chunk) {
            out.bytes_with_copy += CHUNK.min(new.len() - at);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(chunks: &[u8]) -> Vec<u8> {
        chunks.iter().flat_map(|c| vec![*c; CHUNK]).collect()
    }

    #[test]
    fn one_byte_costs_its_page_and_its_chunk() {
        let old = image(&[1, 2, 3, 4]);
        let mut new = old.clone();
        new[CHUNK * 3 + 5] = 9;
        let d = delta(&old, &new);
        assert_eq!((d.pages, d.pages_changed, d.chunks_changed), (2, 1, 1));
        assert_eq!((d.bytes_in_place, d.bytes_with_copy), (PAGE, CHUNK));
    }

    #[test]
    fn moved_chunks_change_in_place_but_are_copied_in_ab() {
        let d = delta(&image(&[1, 2, 3, 4]), &image(&[9, 1, 2, 3]));
        assert_eq!((d.pages_changed, d.chunks_changed), (2, 4));
        assert_eq!(d.bytes_with_copy, CHUNK);
    }

    #[test]
    fn a_shorter_image_leaves_the_old_tail() {
        let d = delta(&image(&[1, 2, 3, 4]), &image(&[1, 2]));
        assert_eq!((d.pages, d.pages_changed, d.bytes_in_place), (1, 0, 0));
    }

    #[test]
    fn a_longer_image_pays_for_the_new_bytes_only() {
        let mut new = image(&[1, 2]);
        new.push(7);
        let d = delta(&image(&[1, 2]), &new);
        assert_eq!((d.pages, d.pages_changed, d.bytes_in_place), (2, 1, 1));
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(flash_image(b"").is_err());
        assert!(flash_image(&[0x7f, b'E', b'L', b'F', 1, 1, 1, 0]).is_err());
        assert!(flash_image(&[0u8; 4096]).is_err());
    }
}
