//! Offline loudness measurements shared by the mixer and MCP.
use pm_kernel::Published;
use pm_mcp::{Error, Result};
use serde_json::{Value, json};
use std::sync::Arc;

fn failed(error: impl std::fmt::Display) -> Error {
    Error {
        code: "export_failed".into(),
        message: error.to_string(),
        backing: Some("pm-engine-service".into()),
    }
}
/// The loudness of each span of a measured programme (its 100 ms blocks
/// from `origin` seconds, its peaks at `rate` per second, linear) and of each
/// group of spans read together, as `{spans, groups}`.
pub(crate) fn span_loudness(
    blocks: &pm_audio::loudness::Blocks,
    origin: f64,
    peaks: &[f64],
    rate: f64,
    peak_key: &str,
    spans: &[(f64, f64, Option<String>)],
) -> Value {
    let block = |t: f64, up: bool| -> usize {
        let x = ((t - origin) * 10.).max(0.);
        (if up { x.ceil() } else { x.floor() }) as usize
    };
    let peak = |a: f64, b: f64| -> f64 {
        let lo = (((a - origin) * rate).floor().max(0.) as usize).min(peaks.len());
        let hi = (((b - origin) * rate).ceil().max(0.) as usize).clamp(lo, peaks.len());
        peaks[lo..hi].iter().copied().fold(0., f64::max)
    };
    let db = |v: Option<f64>| v.map(|x| (x * 10.).round() / 10.);
    let peak_db = |p: f64| (p > 1e-9).then(|| (20. * p.log10() * 10.).round() / 10.);
    let mut out = vec![];
    let mut groups: Vec<(String, Vec<(usize, usize)>, f64, f64, usize)> = vec![];
    for (a, b, g) in spans {
        let range = (block(*a, false), block(*b, true));
        let r = blocks.spans(&[range]);
        let p = peak(*a, *b);
        let mut v = json!({"start": a, "end": b, "integratedLufs": db(r.integrated), "shortTermMaxLufs": db(r.short_term_max),
            "momentaryMaxLufs": db(r.momentary_max)});
        v[peak_key] = json!(peak_db(p));
        if let Some(g) = g {
            v["group"] = json!(g);
            match groups.iter_mut().find(|x| &x.0 == g) {
                Some(x) => {
                    x.1.push(range);
                    x.2 += b - a;
                    x.3 = x.3.max(p);
                    x.4 += 1;
                }
                None => groups.push((g.clone(), vec![range], b - a, p, 1)),
            }
        }
        out.push(v);
    }
    let groups: Vec<Value> = groups
        .iter()
        .map(|(g, ranges, seconds, p, n)| {
            let r = blocks.spans(ranges);
            let mut v = json!({"group": g, "spans": n, "seconds": (seconds * 100.).round() / 100., "integratedLufs": db(r.integrated),
                "shortTermMaxLufs": db(r.short_term_max), "momentaryMaxLufs": db(r.momentary_max)});
            v[peak_key] = json!(peak_db(*p));
            v
        })
        .collect();
    json!({"spans": out, "groups": groups})
}

/// Measures the composition's rendered audio mix through the app's own
/// offline mixer and BS.1770 loudness + 4× oversampled true-peak meter:
/// `pm.audio.mixLoudness` and the Audio panel's loudness target.
pub(crate) fn measure_mix(
    published: &Published,
    profile: &std::path::Path,
    start: f64,
    end: f64,
    spans: &[(f64, f64, Option<String>)],
) -> Result<pm_mcp::media_tools::MixLoudness> {
    const RATE: u32 = 48_000;
    let comp_id = published.snapshot.render_comp();
    let media = crate::media::for_session(
        &published.snapshot,
        &published.media,
        published.path.as_deref(),
        &crate::media::cache_root(profile),
    )
    .map_err(failed)?;
    let originals = media.catalog.originals;
    let resolver = move |asset_id: &str| originals.get(asset_id).cloned();
    let cache = pm_audio::SourceCache::new(64 << 20, 0);
    let result = (|| -> Result<pm_mcp::media_tools::MixLoudness> {
        let graph = pm_audio::MixGraph::build(
            &published.snapshot.document,
            &comp_id,
            &mut pm_eval::Evaluator::new(),
            &cache,
            &resolver,
        )
        .map_err(failed)?;
        let master_gain = graph.master;
        let first = (start * f64::from(RATE)).round().max(0.0) as i64;
        let end = (end * f64::from(RATE)).round().max(first as f64) as i64;
        if end <= first || (graph.voices.is_empty() && graph.problems.is_empty()) {
            return Ok(pm_mcp::media_tools::MixLoudness {
                integrated_lufs: None,
                loudness_range_lu: None,
                true_peak_db: None,
                sample_peak_db: None,
                clipping: false,
                peak_p95_db: None,
                noise_floor_lufs: None,
                sibilance_db: None,
                master_gain,
                errors: vec![],
                spans: Value::Null,
            });
        }
        let mut errors: Vec<(String, String)> = graph
            .problems
            .iter()
            .map(|(voice, _, message)| (voice.clone(), message.clone()))
            .collect();
        let mut mixer = pm_audio::Mixer::new(
            pm_audio::MixFormat::stereo(RATE),
            published.snapshot.document.clone(),
            Arc::new(graph),
            pm_eval::Evaluator::new(),
            cache.clone(),
        );
        let measured = pm_audio::loudness::measure_mix(&mut mixer, first, end).map_err(failed)?;
        errors.extend(measured.errors.iter().cloned());
        let spans = if spans.is_empty() {
            Value::Null
        } else {
            let peaks: Vec<f64> = measured.peaks.iter().map(|p| f64::from(*p)).collect();
            span_loudness(
                &measured.blocks,
                first as f64 / f64::from(RATE),
                &peaks,
                100.,
                "truePeakDb",
                &spans,
            )
        };
        Ok(pm_mcp::media_tools::MixLoudness {
            integrated_lufs: measured.integrated_lufs,
            loudness_range_lu: measured.loudness_range_lu,
            true_peak_db: measured.true_peak_db,
            sample_peak_db: measured.sample_peak_db,
            clipping: measured.clipping,
            peak_p95_db: measured.peak_p95_db,
            noise_floor_lufs: measured.noise_floor_lufs,
            sibilance_db: measured.sibilance_db,
            master_gain,
            errors,
            spans,
        })
    })();
    cache.shutdown();
    result
}
