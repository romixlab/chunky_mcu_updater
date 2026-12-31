//! expect: code would lie in both flash banks, which fails with the prefetch on (ES0548 section 2.2.10)
use chunky::series::*;

const LAYOUT: Layout = Layout::checked(
    Chip::single(Line::G0B1, 512 * 1024),
    Board {
        profile: Profile::Swap,
        bootloader: 24 * 1024,
        config: 0,
        chunk: 2048,
        image: ImageSize::Exact(240 * 1024),
        factory: false,
    },
);

fn main() {
    println!("{:?}", LAYOUT);
}
