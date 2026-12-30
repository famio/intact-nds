//! A stand-in for the console's 256 KB of firmware flash: the header, the wireless
//! chip's settings, and the user's, which games read.

pub const SIZE: usize = 0x4_0000;
/// Where the first of the two copies of the settings is.
const SETTINGS: usize = 0x3_FE00;
/// The wireless chip's settings, with their checksum before them; the console's address; the kind
/// of radio, then the bits of each of its settings, how many of them are set at the start, and how
/// many more a channel has where the kind is 3.
const WIFI: usize = 0x2C;
const WIFI_LENGTH: usize = 0x138;
const ADDRESS: usize = 0x36;
pub const RADIO: usize = 0x40;
pub const RADIO_SETTINGS: usize = 0xCE;
/// Two settings for each channel where the kind is another.
pub const CHANNELS: usize = 0xF2;
/// The settings' bytes a game finds in main memory.
pub const SETTINGS_SIZE: usize = 0x70;

/// The languages a console is set to.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Language {
    #[default]
    Japanese = 0,
    English = 1,
    French = 2,
    German = 3,
    Italian = 4,
    Spanish = 5,
}

/// What a person sets in the console's menu, which games can read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// The person's name, of which the first 10 characters are taken.
    pub name: String,
    /// A message, of which the first 26 characters are taken.
    pub message: String,
    /// The language games are to be in.
    pub language: Language,
    /// The favourite colour, 0 to 15.
    pub colour: u8,
    /// The birthday's month and day.
    pub birthday: (u8, u8),
    /// What tells the console from others when it plays wirelessly: the end of its address.
    pub address: [u8; 3],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            name: "Intact".into(),
            message: String::new(),
            language: Language::default(),
            colour: 0,
            birthday: (1, 1),
            address: [0x49, 0x4E, 0x54],
        }
    }
}

/// Where the touch screen's converter reads the calibration points, 12 bits, and the pixels
/// they are at, counted from 1: 14 steps a pixel, over much of a console's range. The first is
/// the corner, so that no pixel comes out before it.
const POINTS: [([u16; 2], [u8; 2]); 2] =
    [([0x100, 0x100], [1, 1]), ([0x100 + 14 * 254, 0x100 + 14 * 190], [255, 191])];

/// The checksum the DS keeps with nearly everything: CRC-16 with the polynomial 0xA001.
pub fn crc16(start: u16, bytes: &[u8]) -> u16 {
    bytes.iter().fold(start, |crc, &byte| {
        (0..8).fold(crc ^ byte as u16, |crc, _| {
            crc >> 1 ^ if crc & 1 != 0 { 0xA001 } else { 0 }
        })
    })
}

fn put16(out: &mut [u8], at: usize, value: u16) {
    out[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

/// Writes `text` as UTF-16 at `at`, and its length in units at `length_at`.
fn put_text(out: &mut [u8], at: usize, length_at: usize, most: usize, text: &str) {
    let mut length = 0;
    for c in text.chars() {
        let mut units = [0; 2];
        let units = c.encode_utf16(&mut units);
        if length + units.len() > most {
            break;
        }
        for unit in units {
            put16(out, at + length * 2, *unit);
            length += 1;
        }
    }
    put16(out, length_at, length as u16);
}

/// Writes the wireless chip's settings, for the radio an old DS has. The registers' values are
/// GBATEK's: what it says is usual ("DS Firmware Wifi Calibration Data"), and its example of one
/// console's radio ("DS Wifi RF9008 Registers") with the narrower filter of later firmware. What
/// each console has its own of, the bytes at 0x65, 0x82, 0x146 to 0x153 and 0x162, is made up, and
/// the chip here does not look at it.
fn put_wifi(flash: &mut [u8], address: [u8; 3]) {
    flash[WIFI..WIFI + WIFI_LENGTH].fill(0);
    put16(flash, WIFI, WIFI_LENGTH as u16);
    flash[0x2F] = 3;
    flash[ADDRESS..ADDRESS + 3].copy_from_slice(&[0x00, 0x09, 0xBF]);
    flash[ADDRESS + 3..ADDRESS + 6].copy_from_slice(&address);
    // Channels 1 to 13.
    put16(flash, 0x3C, 0x3FFE);
    put16(flash, 0x3E, 0xFFFF);
    flash[RADIO..RADIO + 4].copy_from_slice(&[2, 24, 12, 1]);
    let registers = [
        0x0002, 0x0017, 0x0026, 0x1818, 0x0048, 0x4840, 0x0058, 0x0042, 0x0140, 0x8064, 0xE0E0,
        0x2443, 0x000E, 0x0032, 0x01F4, 0x0101,
    ];
    for (n, value) in registers.into_iter().enumerate() {
        put16(flash, 0x44 + n * 2, value);
    }
    for (n, value) in [(0x01, 0x9E), (0x1E, 0xBB), (0x35, 0x1F)] {
        flash[0x64 + n] = value;
    }
    let radio = [
        0x00_C007, 0x12_9C03, 0x14_1728, 0x1A_E8BA, 0x1D_456F, 0x23_FFFA, 0x24_1D50, 0x28_0001,
        0x2C_0000, 0x06_9C03, 0x08_0022, 0x0D_FF6F_u32,
    ];
    let mut put24 = |at: usize, value: u32| {
        flash[at..at + 3].copy_from_slice(&value.to_le_bytes()[..3]);
    };
    for (n, value) in radio.into_iter().enumerate() {
        put24(RADIO_SETTINGS + n * 3, value);
    }
    for n in 0..14 {
        // The frequency over the reference's, 22 MHz: a whole number of 12 bits and 24 bits after
        // the point.
        let megahertz = if n == 13 { 2484 } else { 2412 + n as u64 * 5 } - 374;
        let steps = ((megahertz << 24) / 22) as u32;
        put24(CHANNELS + n * 6, 5 << 18 | (steps >> 18) & 0x3_FFFF);
        put24(CHANNELS + n * 6 + 3, 6 << 18 | steps & 0x3_FFFF);
    }
    flash[0x146..0x154].fill(0xB3);
    flash[0x154..0x162].fill(0x10);
    flash[0x162] = 0x19;
    flash[0x163] = 0xFF;
    let crc = crc16(0, &flash[WIFI..WIFI + WIFI_LENGTH]);
    put16(flash, 0x2A, crc);
}

/// The console's address in `flash`.
pub fn address(flash: &[u8]) -> [u8; 6] {
    flash[ADDRESS..ADDRESS + 6].try_into().unwrap()
}

/// Gives `flash` another address, and its settings the checksum for it.
pub fn set_address(flash: &mut [u8], address: [u8; 6]) {
    flash[ADDRESS..ADDRESS + 6].copy_from_slice(&address);
    let length = u16::from_le_bytes([flash[WIFI], flash[WIFI + 1]]) as usize;
    // A dump that says otherwise is no real one.
    let crc = crc16(0, &flash[WIFI..WIFI + length.min(WIFI_LENGTH)]);
    put16(flash, WIFI - 2, crc);
}

/// Copies what a console is on the air from one flash to another.
pub fn keep_wifi(from: &[u8], to: &mut [u8]) {
    let settings = WIFI - 2..WIFI + WIFI_LENGTH;
    to[settings.clone()].copy_from_slice(&from[settings]);
}

/// The flash with `settings` in it.
pub fn make(settings: &Settings) -> Vec<u8> {
    let mut flash = vec![0xFF; SIZE];
    let header = &mut flash[..0x2A];
    header.fill(0);
    header[0x08..0x0C].copy_from_slice(b"INTA");
    // An old DS.
    header[0x1D] = 0xFF;
    put16(header, 0x20, (SETTINGS / 8) as u16);
    put_wifi(&mut flash, settings.address);

    let mut page = [0xFF; 0x100];
    let user = &mut page[..SETTINGS_SIZE];
    user.fill(0);
    put16(user, 0x00, 5);
    user[0x02] = settings.colour & 15;
    user[0x03] = settings.birthday.0;
    user[0x04] = settings.birthday.1;
    put_text(user, 0x06, 0x1A, 10, &settings.name);
    put_text(user, 0x1C, 0x50, 26, &settings.message);
    for (n, (adc, pixel)) in POINTS.into_iter().enumerate() {
        put16(user, 0x58 + n * 6, adc[0]);
        put16(user, 0x5A + n * 6, adc[1]);
        user[0x5C + n * 6] = pixel[0];
        user[0x5D + n * 6] = pixel[1];
    }
    // Everything has been set, and the cartridge starts by itself.
    put16(user, 0x64, 0xFC40 | 3 << 4 | settings.language as u16);
    let crc = crc16(0xFFFF, user);
    put16(&mut page, 0x72, crc);
    for copy in 0..2 {
        put16(&mut page, 0x70, copy as u16);
        flash[SETTINGS + copy * 0x100..][..0x100].copy_from_slice(&page);
    }
    flash
}

/// The newer of the two copies of the settings in `flash`, where it is and its bytes, if
/// either is whole.
pub fn settings(flash: &[u8]) -> Option<(usize, &[u8])> {
    let word = |at: usize| u16::from_le_bytes([flash[at], flash[at + 1]]);
    let base = word(0x20) as usize * 8;
    if base + 0x200 > flash.len() {
        return None;
    }
    let whole = |at: usize| crc16(0xFFFF, &flash[at..at + SETTINGS_SIZE]) == word(at + 0x72);
    let count = |at: usize| word(at + 0x70) & 0x7F;
    let (first, second) = (base, base + 0x100);
    let at = match (whole(first), whole(second)) {
        (false, false) => return None,
        (true, true) if count(second) == (count(first) + 1) & 0x7F => second,
        (true, _) => first,
        (false, true) => second,
    };
    Some((at, &flash[at..at + SETTINGS_SIZE]))
}

/// What the converter reads with the pen at a pixel, across and down, on a console whose screen
/// was calibrated as the settings in `flash` say.
pub fn touch_reading(flash: &[u8], x: u8, y: u8) -> [u16; 2] {
    let points = settings(flash).map(|(_, user)| {
        [0x58, 0x5E].map(|at| {
            let word = |at: usize| u16::from_le_bytes([user[at], user[at + 1]]);
            ([word(at), word(at + 2)], [user[at + 4], user[at + 5]])
        })
    });
    let line = |points: &[([u16; 2], [u8; 2]); 2], side: usize, at: u8| {
        let [(adc, pixel), (adc2, pixel2)] = points;
        let across = pixel2[side] as i32 - pixel[side] as i32;
        let rise = adc2[side] as i32 - adc[side] as i32;
        // The middle of the pixel, so that no rounding of a game's leads to the one before.
        let halves = (at as i32 - (pixel[side] as i32 - 1)) * 2 + 1;
        (across != 0 && rise != 0).then(|| adc[side] as i32 + (halves * rise).div_euclid(across * 2))
    };
    [x, y]
        .into_iter()
        .enumerate()
        .map(|(side, at)| {
            let read = points.as_ref().and_then(|points| line(points, side, at));
            read.or_else(|| line(&POINTS, side, at)).unwrap_or(0).clamp(0, 0xFFF) as u16
        })
        .collect::<Vec<_>>()
        .try_into()
        .unwrap()
}
