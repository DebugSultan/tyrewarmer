//! Shape and content of the fake library.

pub const BLOCK: u64 = 4096;

pub struct Entry {
    pub path: String,
    pub size: u64,
}

impl Entry {
    /// The path as this system writes it: the content depends on `path`, the same everywhere.
    pub fn native(&self) -> String {
        self.path.replace('\\', std::path::MAIN_SEPARATOR_STR)
    }
}

/// splitmix64
pub fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

pub fn seed(path: &str) -> u64 {
    path.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

/// Fills `buf` with the content of the file at `off`, which must be a multiple of [`BLOCK`].
pub fn fill(seed: u64, off: u64, buf: &mut [u8]) {
    assert_eq!(off % BLOCK, 0);
    for (i, block) in buf.chunks_mut(BLOCK as usize).enumerate() {
        let mut state = seed ^ (off / BLOCK + i as u64).wrapping_mul(0xd6e8_feb8_6659_fd93);
        for word in block.chunks_mut(8) {
            word.copy_from_slice(&next(&mut state).to_le_bytes()[..word.len()]);
        }
    }
}

pub fn car(i: u32) -> String {
    format!("content\\cars\\car_{i:03}\\")
}

pub fn track(i: u32) -> String {
    format!("content\\tracks\\track_{i:02}\\")
}

pub fn entries(cars: u32, tracks: u32, big_mb: u64) -> Vec<Entry> {
    let mut out = Vec::new();
    // Sizes vary by path, between `min` and `max` KiB, and are rarely a multiple of the block.
    let mut add = |path: String, min: u64, max: u64| {
        let mut s = seed(&path) ^ 0x5157;
        let size = min * 1024 + next(&mut s) % ((max - min) * 1024 + 1);
        out.push(Entry { path, size });
    };
    add("acs.exe".into(), 20_000, 24_000);
    for i in 0..cars {
        let c = car(i);
        add(format!("{c}car_{i:03}.kn5"), 25_000, 60_000);
        add(format!("{c}collider.kn5"), 10, 40);
        add(format!("{c}data.acd"), 60, 200);
        add(format!("{c}sfx\\car_{i:03}.bank"), 8_000, 25_000);
        add(format!("{c}ui\\ui_car.json"), 1, 6);
        add(format!("{c}ui\\badge.png"), 10, 60);
        for a in 0..8 {
            add(format!("{c}animations\\anim_{a}.ksanim"), 4, 300);
        }
        for s in 0..4 {
            for f in ["body.dds", "details.dds", "glass.dds", "rims.dds"] {
                add(format!("{c}skins\\skin_{s}\\{f}"), 300, 5_500);
            }
            add(format!("{c}skins\\skin_{s}\\preview.jpg"), 100, 400);
            add(format!("{c}skins\\skin_{s}\\ui_skin.json"), 1, 2);
        }
    }
    for i in 0..tracks {
        let t = track(i);
        for part in 0..5 {
            add(format!("{t}part_{part}.kn5"), 20_000, 120_000);
        }
        for f in 0..30 {
            add(format!("{t}data\\cfg_{f:02}.ini"), 1, 30);
        }
        for f in 0..40 {
            add(format!("{t}extension\\tex_{f:02}.dds"), 100, 3_000);
        }
        add(format!("{t}ai\\fast_lane.ai"), 500, 4_000);
        add(format!("{t}ui\\ui_track.json"), 1, 4);
        add(format!("{t}ui\\outline.png"), 20, 100);
    }
    if big_mb > 0 {
        out.push(Entry { path: "packs\\huge.pak".into(), size: big_mb << 20 | 1234 });
    }
    out
}
