//! builds
use chunky::chips::STM32F103CB_GOLDEN_LAYOUT;
use chunky::geometry::FlashGeometry;
use chunky::series::*;

const GOLDEN: FlashGeometry = STM32F103CB_GOLDEN_LAYOUT.geometry();

const LAYOUT: Layout = Layout::checked(
    Chip::dual(Line::G0B1, 512 * 1024),
    Board {
        profile: Profile::InPlace,
        bootloader: 64 * 1024,
        config: 8 * 1024,
        chunk: 2048,
        image: ImageSize::Max,
        factory: false,
    },
);
const _: () = assert!(LAYOUT.code_end == 256 * 1024);

fn main() {
    println!("{:?} {:?}", GOLDEN, LAYOUT.geometry());
}
