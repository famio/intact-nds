//! The stand-ins for the console's BIOSes, our own, for when there is no dump of them: built
//! from `stand-in` by its `build.sh`.

pub fn arm9() -> Vec<u8> {
    include_bytes!("../stand-in/arm9.bin").to_vec()
}

pub fn arm7() -> Vec<u8> {
    include_bytes!("../stand-in/arm7.bin").to_vec()
}
