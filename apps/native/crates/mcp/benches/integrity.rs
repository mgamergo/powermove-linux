//! cargo bench -p pm-mcp --bench integrity
//! Adjacent segments of one recording, with one clip displaced by a second.
use pm_mcp::integrity::broken;
use serde_json::json;
use std::{collections::HashSet, hint::black_box, time::Instant};

fn main() {
    for n in [50usize, 150, 300, 500] {
        let before = json!({"layers": (0..n).map(|i| json!({
            "id":format!("C{i}"), "type":"video", "from":i, "dur":1,
            "d":{"asset":"a","embeddedAudio":true}
        })).collect::<Vec<_>>()});
        let mut after = before.clone();
        after["layers"][n / 2]["from"] = json!(n / 2 + 1);
        let placed = HashSet::new();
        let mut times = [0; 5];
        for t in &mut times {
            let start = Instant::now();
            let issues = black_box(broken(&before, &after, &placed, 30.));
            *t = start.elapsed().as_nanos();
            assert!(issues.iter().any(|s| s.contains("gap")));
            assert!(issues.iter().any(|s| s.contains("doubled audio")));
        }
        times.sort_unstable();
        println!("{n} clips  median {:.3} ms", times[2] as f64 / 1e6);
    }
}
