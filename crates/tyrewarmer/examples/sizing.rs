//! How large should the SSD be? Simulates months of play with the real index of the cache.
//!
//! The result depends on the habits assumed below, which are a model and not a measurement:
//! run with other values to see how much they matter (`sizing <variety> <sessions>`).

use tyrewarmer::index::Index;

/// Lines of the simulated cache in a GB and in a MB: 4 MiB each, enough for things this large.
const GB: u32 = 256;
const fn mb(n: u32) -> u32 {
    n / 4
}

struct Rng(u64);
impl Rng {
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn below(&mut self, n: u64) -> u64 {
        (self.unit() * n as f64) as u64
    }
    /// Item 0 is the favourite; `s` near 0 means no favourites, above 1 means few of them.
    fn zipf(&mut self, n: u64, s: f64) -> u64 {
        if (s - 1.0).abs() < 1e-6 {
            return ((n as f64).powf(self.unit()) as u64).clamp(1, n) - 1;
        }
        let e = 1.0 - s;
        ((1.0 + self.unit() * ((n as f64).powf(e) - 1.0)).powf(1.0 / e) as u64).clamp(1, n) - 1
    }
}

/// Lines read in a session, as (first, count), or by something that only passes over them: one time
/// in 8 a whole game (installed, verified or backed up), one in 30 everything (an antivirus).
struct Session {
    read: Vec<(u32, u32)>,
    passed: Option<(u32, u32)>,
}

fn sessions(hdd_gb: u32, variety: f64, count: usize, passes: bool, rng: &mut Rng) -> Vec<Session> {
    let filled = hdd_gb * 8 / 10;
    // Assetto Corsa with mods: up to 400 GB, 60% cars of ~100 MB and 40% tracks of ~500 MB.
    let ac = filled.min(400);
    let (cars, tracks) = ((ac * 6 / 10 * 1024 / 100).max(1), (ac * 4 / 10 * 1024 / 500).max(1));
    let first_track = 3 * GB;
    let first_car = first_track + tracks * mb(500);
    // The rest: games of 20 to 140 GB.
    let (mut games, mut left, mut at) = (Vec::new(), filled - ac, first_car + cars * mb(100));
    while left >= 20 {
        let g = (20 + rng.below(121) as u32).min(left);
        games.push((at, g, rng.below(g.into()) as u32));
        at += g * GB;
        left -= g;
    }
    let mut last_game = 0;
    (0..count)
        .map(|_| {
            let mut read = Vec::new();
            if games.is_empty() || rng.unit() < 0.5 {
                read.push((0, 3 * GB));
                read.push((first_track + rng.zipf(tracks.into(), variety) as u32 * mb(500), mb(500)));
                for _ in 0..1 + rng.below(12) {
                    read.push((first_car + rng.zipf(cars.into(), variety) as u32 * mb(100), mb(100)));
                }
            } else {
                if rng.unit() > 0.8 {
                    last_game = rng.zipf(games.len() as u64, variety) as usize;
                }
                // 15% of a game is read every time, plus 5 GB of levels that move on slowly.
                let (start, size, progress) = &mut games[last_game];
                let core = (*size * 15 / 100).max(1);
                read.push((*start, core * GB));
                read.extend((0..5).map(|b| (*start + (core + (*progress + b) % (*size - core).max(1)) * GB, GB)));
                *progress += 2;
            }
            let passed = match rng.unit() {
                _ if !passes => None,
                x if x < 1.0 / 30.0 => Some((0, filled * GB)),
                x if x < 1.0 / 30.0 + 1.0 / 8.0 => Some(match games.get(rng.below(games.len() as u64 + 1) as usize) {
                    Some((start, size, _)) => (*start, size * GB),
                    None => (0, ac * GB),
                }),
                _ => None,
            };
            Session { read, passed }
        })
        .collect()
}

/// Share of the bytes that came from the SSD, after the first third of the sessions.
fn hit_rate(sessions: &[Session], cache_gb: u32) -> f64 {
    let mut index = Index::new(cache_gb * GB);
    let (mut hit, mut total) = (0u64, 0u64);
    for (t, session) in sessions.iter().enumerate() {
        // One a day, and half a day later the rest.
        let day = 86400 * t as u32;
        let parts = session.read.iter().map(|r| (r, day, true)).chain(session.passed.iter().map(|r| (r, day + 43200, false)));
        for (&(first, count), now, counts) in parts {
            for line in first..first + count {
                let found = index.lookup(line, now);
                if counts && t >= sessions.len() / 3 {
                    total += 1;
                    hit += u64::from(found.is_some());
                }
                match found {
                    Some(h) => index.unpin(h.slot),
                    None => {
                        let slot = index.allocate().unwrap();
                        index.commit(slot, line, 0, now);
                    }
                }
            }
        }
    }
    hit as f64 / total as f64
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let count: usize = args.get(2).map_or(240, |a| a.parse().unwrap());
    let varieties: Vec<f64> = args.get(1).map_or(vec![1.2, 1.0, 0.7], |a| vec![a.parse().unwrap()]);
    let caches = [16, 32, 64, 128, 256, 512, 1024, 2048u32];
    for (variety, passes) in varieties.into_iter().flat_map(|v| [(v, false), (v, true)]) {
        println!("\n{}", if passes { "with whole games and the whole drive read now and then" } else { "only playing" });
        println!("habits {variety} (1.2 = few favourites, 0.7 = always something new), {count} sessions; % of data served by the SSD");
        println!("{:>8} | {}", "HDD", caches.map(|c| format!("{c:>5}G")).join(" "));
        let rows: Vec<String> = std::thread::scope(|scope| {
            let jobs: Vec<_> = [500u32, 1000, 2000, 4000, 8000]
                .map(|hdd| {
                    scope.spawn(move || {
                        let seeds = 6;
                        let mut sum = [0.0; 8];
                        for seed in 1..=seeds {
                            let s = sessions(hdd, variety, count, passes, &mut Rng(seed * 0x9e37_79b9));
                            for (total, cache) in sum.iter_mut().zip(caches) {
                                *total += hit_rate(&s, cache) * 100.0 / seeds as f64;
                            }
                        }
                        format!("{hdd:>7}G | {}", sum.map(|p| format!("{p:>5.1}%")).join(" "))
                    })
                })
                .into_iter()
                .collect();
            jobs.into_iter().map(|j| j.join().unwrap()).collect()
        });
        println!("{}", rows.join("\n"));
    }
}
