//! cargo run --release --example bench -- <dir> [runs]
//! cargo run --release --example bench -- make <dir> <count>   (a fixture folder of empty files)
//!
//! Per run: listing, name sort, typing a filter one key at a time (a full sort plus filter per
//! key, as now, against filtering an order sorted once: audit item 11), and date groups (the
//! worker's grouping and the list's second pass over the same rows: item 16).
use std::time::{Duration, Instant, SystemTime};

use kestrel::groups::{by_date, group_order, local_day, today};
use kestrel::listing::list_dir;
use kestrel::sort::{Sort, SortKey, filter_order, fold, sorted_order};

fn make(dir: &str, count: usize) {
    let dir = std::path::Path::new(dir);
    std::fs::create_dir_all(dir).unwrap();
    const WORDS: [&str; 8] = ["report", "IMG", "notes", "invoice", "react-dom", "budget", "photo", "draft"];
    let now = SystemTime::now();
    for i in 0..count {
        let name = format!("{} {i:06}.{}", WORDS[i % WORDS.len()], ["txt", "jpg", "pdf", "docx"][i % 4]);
        let file = std::fs::File::create(dir.join(name)).unwrap();
        // Dates spread over about 13 months, so every date group has rows.
        let age = Duration::from_secs((i as u64 * 7919 % 400) * 86_400 + i as u64 % 86_400);
        file.set_modified(now - age).unwrap();
    }
    println!("made {count} files in {}", dir.display());
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("make") {
        return make(&args[1], args[2].parse().unwrap());
    }
    let dir = args.first().expect("usage: bench <dir> [runs]");
    let runs: u32 = args.get(1).map_or(5, |r| r.parse().unwrap());
    let by_name = Sort { key: SortKey::Name, descending: false };
    let typed = "react-dom 01";
    for run in 1..=runs {
        let t = Instant::now();
        let snap = list_dir(dir.as_ref()).unwrap();
        let listed = t.elapsed();
        let t = Instant::now();
        let order = sorted_order(&snap, by_name, true, &Default::default());
        let sorted = t.elapsed();

        // Item 11: every key of `typed`, as the filter box does now and with the order reused.
        let (mut full, mut reuse, mut shown) = (Duration::ZERO, Duration::ZERO, 0);
        for end in 1..=typed.len() {
            let needle = fold(&typed[..end].encode_utf16().collect::<Vec<_>>());
            let t = Instant::now();
            let a = filter_order(&snap, &sorted_order(&snap, by_name, true, &Default::default()), &needle);
            full += t.elapsed();
            let t = Instant::now();
            let b = filter_order(&snap, &order, &needle);
            reuse += t.elapsed();
            assert_eq!(a, b, "the same rows either way");
            shown = b.len();
        }

        // Item 16: date groups on the worker, then the list's own pass converting every date again.
        let t = Instant::now();
        let mut grouped = order.clone();
        group_order(&snap, &mut grouped, today());
        let grouping = t.elapsed();
        let t = Instant::now();
        let days = grouped.iter().map(|&e| local_day(snap.entries[e as usize].modified));
        let sections = by_date(days, today());
        let ui_pass = t.elapsed();

        println!(
            "run {run}: {} items, list {listed:.1?}, sort {sorted:.1?} | filter \"{typed}\" ({} keys, {shown} left): \
             sort+filter {full:.1?}, filter only {reuse:.1?} | groups: worker {grouping:.1?}, list pass {ui_pass:.1?} ({} groups)",
            order.len(),
            typed.len(),
            sections.len()
        );
    }
}
