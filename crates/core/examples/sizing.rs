//! How large should the SSD be? Simulates months of play with the real eviction code.
//!
//! The result depends on the habits assumed below, which are a model and not a measurement:
//! run with other values to see how much they matter (`sizing <variety> <sessions>`).

use std::collections::HashMap;
use tw_core::evict::{needed, select, Candidate};

const GB: u64 = 1 << 30;
const MB: u64 = 1 << 20;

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

type Item = (u8, u64, u64);

/// Everything read in each session, as (item, bytes).
fn sessions(hdd_gb: u64, variety: f64, count: usize, rng: &mut Rng) -> Vec<Vec<(Item, u64)>> {
    let filled = hdd_gb * 8 / 10;
    // Assetto Corsa with mods: up to 400 GB, 60% cars of ~100 MB and 40% tracks of ~500 MB.
    let ac = filled.min(400);
    let (cars, tracks) = ((ac * 6 / 10 * 1024 / 100).max(1), (ac * 4 / 10 * 1024 / 500).max(1));
    // The rest: games of 20 to 140 GB.
    let (mut games, mut left) = (Vec::new(), filled - ac);
    while left >= 20 {
        let g = (20 + rng.below(121)).min(left);
        games.push((g, rng.below(g)));
        left -= g;
    }
    let mut last_game = 0;
    (0..count)
        .map(|_| {
            let mut read = Vec::new();
            if games.is_empty() || rng.unit() < 0.5 {
                read.push(((0, 0, 0), 3 * GB));
                read.push(((1, rng.zipf(tracks, variety), 0), 500 * MB));
                for _ in 0..1 + rng.below(12) {
                    read.push(((2, rng.zipf(cars, variety), 0), 100 * MB));
                }
            } else {
                if rng.unit() > 0.8 {
                    last_game = rng.zipf(games.len() as u64, variety) as usize;
                }
                // 15% of a game is read every time, plus 5 GB of levels that move on slowly.
                let (size, progress) = &mut games[last_game];
                let core = (*size * 15 / 100).max(1);
                read.extend((0..core).map(|b| ((3, last_game as u64, b), GB)));
                read.extend((0..5).map(|b| ((3, last_game as u64, core + (*progress + b) % (*size - core).max(1)), GB)));
                *progress += 2;
            }
            read
        })
        .collect()
}

/// Share of the bytes that came from the SSD, after the first third of the sessions.
fn hit_rate(sessions: &[Vec<(Item, u64)>], cache: u64) -> f64 {
    let mut held: HashMap<Item, Candidate<Item>> = HashMap::new();
    let (mut used, mut hit, mut total) = (0, 0, 0);
    for (t, session) in sessions.iter().enumerate() {
        for (i, &(id, bytes)) in session.iter().enumerate() {
            let now = (t * 100_000 + i) as u64;
            let present = held.contains_key(&id);
            if t >= sessions.len() / 3 {
                total += bytes;
                hit += if present { bytes } else { 0 };
            }
            if !present {
                let need = needed(used, cache, u64::MAX / 2, 0, bytes);
                if need > 0 {
                    for v in select(held.values().cloned().collect(), need, now) {
                        used -= v.bytes;
                        held.remove(&v.id);
                    }
                }
                used += bytes;
            }
            held.insert(id, Candidate { id, bytes, last_use: now, used: true });
        }
    }
    hit as f64 / total as f64
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let count: usize = args.get(2).map_or(240, |a| a.parse().unwrap());
    let varieties: Vec<f64> = args.get(1).map_or(vec![1.2, 1.0, 0.7], |a| vec![a.parse().unwrap()]);
    let caches = [16, 32, 64, 128, 256, 512, 1024, 2048u64];
    for variety in varieties {
        println!("\nhabits {variety} (1.2 = few favourites, 0.7 = always something new), {count} sessions; % of data served by the SSD");
        println!("{:>8} | {}", "HDD", caches.map(|c| format!("{c:>5}G")).join(" "));
        let rows: Vec<String> = std::thread::scope(|scope| {
            let jobs: Vec<_> = [500u64, 1000, 2000, 4000, 8000]
                .map(|hdd| {
                    scope.spawn(move || {
                        let seeds = 6;
                        let mut sum = [0.0; 8];
                        for seed in 1..=seeds {
                            let s = sessions(hdd, variety, count, &mut Rng(seed * 0x9e37_79b9));
                            for (total, cache) in sum.iter_mut().zip(caches) {
                                *total += hit_rate(&s, cache * GB) * 100.0 / seeds as f64;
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
