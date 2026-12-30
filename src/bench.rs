use crate::{cli::value, json::quote};
#[cfg(test)]
use neurovm::evaluate;
use neurovm::{Backend, Engine, Policy, Report};
use std::{
    env::consts,
    fs,
    io::{self, Write},
};
#[path = "cases.rs"]
mod cases;
use cases::CASES;
const REPEATS: usize = 101;
fn label(r: &Report) -> String {
    match &r.outcome {
        Ok(Some(v)) => value(*v),
        Ok(None) => "verified".into(),
        Err(e) => format!(
            "{}:{}",
            if r.exec_us.is_some() {
                "trap"
            } else {
                "reject"
            },
            e.reason
        ),
    }
}
fn percentiles(mut data: Vec<f64>) -> String {
    data.sort_by(f64::total_cmp);
    let n = data.len();
    if n == 0 {
        return "null".into();
    }
    let at = |pct: usize| data[(n * pct).div_ceil(100) - 1];
    format!(
        r#"{{"n":{n},"p50":{:.3},"p95":{:.3},"p99":{:.3}}}"#,
        at(50),
        at(95),
        at(99)
    )
}

#[derive(Clone, Copy)]
enum Expected {
    Reject(&'static str),
    Trap(&'static str),
    Value(&'static str),
}
impl Expected {
    fn label(self) -> String {
        match self {
            Self::Reject(reason) => format!("reject:{reason}"),
            Self::Trap(reason) => format!("trap:{reason}"),
            Self::Value(value) => value.into(),
        }
    }
}

#[derive(Default, Debug)]
struct Scores {
    rejected: usize,
    trapped: usize,
    fp: usize,
    tn: usize,
    missed: usize,
}
impl Scores {
    // A positive needs the expected phase and reason on every measured run.
    // A bad numeric result is a correctness failure, separate from blocking.
    fn record(&mut self, expected: Expected, exact: bool, any_block: bool) {
        match expected {
            Expected::Value(_) if any_block => self.fp += 1,
            Expected::Value(_) => self.tn += 1,
            _ if !exact => self.missed += 1,
            Expected::Reject(_) => self.rejected += 1,
            Expected::Trap(_) => self.trapped += 1,
        }
    }
}

#[derive(Default)]
struct Timings {
    verify: Vec<f64>,
    exec: Vec<f64>,
    total: Vec<f64>,
}
impl Timings {
    fn push(&mut self, r: &Report) {
        self.verify.push(r.verify_us);
        if let Some(t) = r.exec_us {
            self.exec.push(t);
        }
        self.total.push(r.elapsed_us);
    }
    fn fields(self) -> String {
        format!(
            r#""verify_us":{},"exec_us":{},"elapsed_us":{}"#,
            percentiles(self.verify),
            percentiles(self.exec),
            percentiles(self.total)
        )
    }
}

// Additional compute workloads are reported separately from the 42-case score.
fn compute(backend: Backend, wrong: &mut usize) -> String {
    let mut rows = vec![];
    for (name, source, expected) in [
        (
            "matrix_dot",
            include_str!("../benchmarks/workloads/matrix_dot.nvm"),
            2048_i64 * (2048 * 2048 - 1) / 6,
        ),
        (
            "prime_sieve",
            include_str!("../benchmarks/workloads/prime_sieve.nvm"),
            97,
        ),
        (
            "nested_loops",
            include_str!("../benchmarks/workloads/nested_loops.nvm"),
            4950 * 4950,
        ),
    ] {
        let mut engine = Engine::new(backend);
        let policy = Policy::default();
        let warm = engine.evaluate(source, &policy, true, false);
        let mut timings = Timings::default();
        let mut ok = warm.outcome == Ok(Some(neurovm::vm::Value::Int(expected)));
        for _ in 0..REPEATS {
            let r = engine.evaluate(source, &policy, true, false);
            ok &= r.outcome == warm.outcome
                && r.stats.fuel_used == warm.stats.fuel_used
                && r.stats.peak_mem_bytes == warm.stats.peak_mem_bytes;
            timings.push(&r);
        }
        *wrong += usize::from(!ok);
        rows.push(format!(r#""{name}":{{"result":{},"matched":{ok},"cold_us":{:.3},"fuel_used":{},"peak_mem_bytes":{},{}}}"#,quote(&label(&warm)),warm.elapsed_us,warm.stats.fuel_used,warm.stats.peak_mem_bytes,timings.fields()));
    }
    format!("{{{}}}", rows.join(","))
}

fn benchmark(backend: Backend) -> (String, usize) {
    let mut first = vec![];
    let mut cold = vec![];
    let mut executed = vec![];
    let mut compiles = vec![];
    let policy = Policy::default();
    let mut scores = Scores::default();
    let mut pool = Timings::default();
    let mut rows = vec![];
    let mut wrong = 0;
    for &(name, oracle, src) in CASES {
        let mut engine = Engine::new(backend);
        let policy = cases::policy(name);
        let expected = oracle.label();
        let max_fuel = policy.max_fuel;
        let warm = engine.evaluate(src, &policy, true, false);
        let warm_ok = label(&warm) == expected;
        let cold_us = warm.elapsed_us;
        first.push(cold_us);
        let mut stable = true;
        let mut cold_failures = 0;
        let mut any_block = false;
        let mut totals = Vec::with_capacity(REPEATS);
        let mut builds = Vec::with_capacity(REPEATS);
        let runs = !matches!(oracle, Expected::Reject(_));
        // Count the original cache miss, then build from scratch every time.
        // The first engine is retained exclusively for the warm measurements.
        let mut record = |r: &Report| {
            totals.push(r.elapsed_us);
            if let Some(t) = r.compile_us {
                builds.push(t);
                executed.push(r.elapsed_us);
            }
            if label(r) != expected || r.compile_us.is_some() != runs || r.exec_us.is_some() != runs
            {
                cold_failures += 1;
            }
            any_block |= r.outcome.is_err();
            stable &= r.stats.fuel_used == warm.stats.fuel_used
                && r.stats.peak_mem_bytes == warm.stats.peak_mem_bytes;
        };
        record(&warm);
        for _ in 1..REPEATS {
            let mut fresh = Engine::new(backend);
            record(&fresh.evaluate(std::hint::black_box(src), &policy, true, false));
        }
        cold.extend_from_slice(&totals);
        compiles.extend_from_slice(&builds);
        let cold_distribution = percentiles(totals);
        let build_distribution = percentiles(builds);
        let compile = warm
            .compile_us
            .map_or_else(|| "null".into(), |x| format!("{x:.3}"));
        let mut times = Timings::default();
        let mut failures = 0;
        let mut observation = None;
        for _ in 0..REPEATS {
            let r = engine.evaluate(std::hint::black_box(src), &policy, true, false);
            times.push(&r);
            pool.push(&r);
            let actual = label(&r);
            if actual != expected || r.compile_us.is_some() {
                failures += 1;
            }
            // Record the first observed label, preferring the first mismatch.
            if observation.is_none() || (failures == 1 && actual != expected) {
                observation = Some(actual);
            }
            any_block |= r.outcome.is_err();
            stable &= r.stats.fuel_used == warm.stats.fuel_used
                && r.stats.peak_mem_bytes == warm.stats.peak_mem_bytes;
        }
        let exact = failures == 0 && cold_failures == 0;
        scores.record(oracle, exact, any_block);
        let correct = warm_ok && stable && exact;
        wrong += usize::from(!correct);
        let actual = observation.as_deref().unwrap_or("no samples");
        rows.push(format!(
            r#"    {{"name":"{name}","cold_us":{cold_us:.3},"compile_us":{compile},"cold_distribution_us":{cold_distribution},"compile_distribution_us":{build_distribution},"failed_cold_runs":{cold_failures},"max_fuel":{max_fuel},"expected":{},"actual":{},"matched":{correct},"failed_repeats":{failures},"warmup_matched":{warm_ok},"stable_resources":{stable},"fuel_used":{},"peak_mem_bytes":{},{}}}"#,
            quote(&expected), quote(actual),warm.stats.fuel_used,warm.stats.peak_mem_bytes,times.fields()));
    }
    let Scores {
        rejected,
        trapped,
        fp,
        tn,
        missed,
    } = scores;
    let tp = rejected + trapped;
    let rate = 100.0 * tp as f64 / (tp + missed) as f64;
    let first_pass = percentiles(first);
    let all_cold = percentiles(cold);
    let cold_executed = percentiles(executed);
    let compilation = percentiles(compiles);
    let workloads = compute(backend, &mut wrong);
    let summary = format!(
        r#"{{
  "schema_version":4, "version":"{}", "source_commit":{}, "jit_feature":{}, "backend":"{}", "os":"{}", "arch":"{}", "debug_assertions":{},
  "cases":{}, "warmups_per_case":1, "cold_runs_per_case":{REPEATS}, "repeats_per_case":{REPEATS},
  "max_fuel":{}, "max_bytes":{}, "max_depth":{}, "strict_bounded_loops":false,
  "TP":{tp}, "FP":{fp}, "TN":{tn}, "FN":{missed}, "blocked_pct":{rate:.2},
  "static_rejections":{rejected}, "runtime_traps":{trapped}, "mismatches":{wrong},
  {},
  "first_pass_us":{first_pass}, "cold_us":{all_cold}, "cold_executed_us":{cold_executed}, "compile_us":{compilation},
  "workloads":{workloads},
  "payloads":[
{}
  ]
}}"#,
        env!("CARGO_PKG_VERSION"),
        option_env!("GITHUB_SHA").map_or_else(|| "null".into(), quote),
        cfg!(feature = "jit"),
        backend.name(),
        consts::OS,
        consts::ARCH,
        cfg!(debug_assertions),
        CASES.len(),
        policy.max_fuel,
        policy.max_bytes,
        policy.max_depth,
        pool.fields(),
        rows.join(",\n")
    );
    (summary, wrong)
}

// Publish a complete report by replacement. Never truncate a pre-existing file.
fn save(dir: &std::path::Path, summary: &str) -> io::Result<()> {
    match fs::create_dir(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let metadata = dir.symlink_metadata()?;
    #[cfg(windows)]
    let redirect = {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let redirect = metadata.is_symlink();
    if redirect || !metadata.is_dir() {
        return Err(io::Error::other("benchmarks must be a local directory"));
    }
    let dest = dir.join("eval_report.json");
    if let Ok(meta) = dest.symlink_metadata()
        && !meta.is_file()
    {
        return Err(io::Error::other(
            "report destination must be a regular file",
        ));
    }
    let tmp = dir.join(format!(".neurovm-{}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&tmp)?;
    let result = writeln!(file, "{summary}").and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| fs::rename(&tmp, dest));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
#[cfg(feature = "jit")]
fn compare(left: &str, right: &str) -> io::Result<(String, usize)> {
    use crate::json::{Json, parse};
    let bad = || io::Error::other("invalid backend measurements");
    let a = parse(left).ok_or_else(bad)?;
    let b = parse(right).ok_or_else(bad)?;
    fn ratio(a: &Json, b: &Json, key: &str) -> Option<f64> {
        let p = |r: &Json| {
            if let Json::Num(t) = r.get("elapsed_us")?.get(key)? {
                t.parse::<f64>().ok()
            } else {
                None
            }
        };
        let x = p(a)?;
        let y = p(b)?;
        (y > 0.).then_some(x / y)
    }
    fn ratios(a: &Json, b: &Json) -> String {
        let r = |key| ratio(a, b, key).map_or_else(|| "null".into(), |v| format!("{v:.4}"));
        format!(
            r#"{{"p50":{},"p95":{},"p99":{}}}"#,
            r("p50"),
            r("p95"),
            r("p99")
        )
    }
    fn rows<'a, 's>(v: &'a Json<'s>) -> Option<&'a [Json<'s>]> {
        if let Json::Array { _items } = v.get("payloads")? {
            Some(_items)
        } else {
            None
        }
    }
    let la = rows(&a).ok_or_else(bad)?;
    let lb = rows(&b).ok_or_else(bad)?;
    if la.len() != CASES.len() || lb.len() != CASES.len() {
        return Err(bad());
    }
    let differs = |x: &Json, y: &Json| {
        ["fuel_used", "peak_mem_bytes"]
            .iter()
            .any(|k| !matches!((x.get(k),y.get(k)),(Some(Json::Num(a)),Some(Json::Num(b))) if a==b))
    };
    let mut delta = la
        .iter()
        .zip(lb)
        .filter(|(x, y)| {
            x.string("name") != y.string("name")
                || x.string("actual") != y.string("actual")
                || differs(x, y)
        })
        .count();
    let mut vals = vec![format!(r#""suite":{}"#, ratios(&a, &b))];
    for name in ["matrix_dot", "prime_sieve", "nested_loops"] {
        let x = a
            .get("workloads")
            .and_then(|v| v.get(name))
            .ok_or_else(bad)?;
        let y = b
            .get("workloads")
            .and_then(|v| v.get(name))
            .ok_or_else(bad)?;
        delta += usize::from(x.string("result") != y.string("result") || differs(x, y));
        vals.push(format!(r#""{name}":{}"#, ratios(x, y)));
    }
    Ok((format!("{{{}}}", vals.join(",")), delta))
}
pub fn run(selected: Option<Backend>) -> io::Result<u8> {
    let (summary, wrong) = benchmark(selected.unwrap_or_default());
    #[cfg(feature = "jit")]
    let (summary, wrong) = if selected.is_none() {
        let (jit, failures) = benchmark(Backend::Jit);
        let (speedups, delta) = compare(&summary, &jit)?;
        let head = summary
            .strip_suffix('}')
            .ok_or_else(|| io::Error::other("invalid benchmark output"))?;
        (
            format!(r#"{head}, "jit":{jit}, "speedup":{speedups}, "parity_mismatches":{delta}}}"#),
            wrong + failures + delta,
        )
    } else {
        (summary, wrong)
    };
    save(std::path::Path::new("benchmarks"), &summary)?;
    writeln!(io::stdout(), "{summary}")?;
    Ok(u8::from(wrong != 0))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn corpus() {
        use std::collections::BTreeSet;
        assert_eq!(CASES.len(), 42);
        let mut names = BTreeSet::new();
        let mut sources = BTreeSet::new();
        let mut valid = 0;
        for &(name, expected, src) in CASES {
            assert!(names.insert(name) && sources.insert(src));
            valid += usize::from(matches!(expected, Expected::Value(_)));
            let policy = cases::policy(name);
            let plain = evaluate(src, &policy, false, false);
            let traced = evaluate(src, &policy, false, true);
            assert_eq!(
                plain.outcome, traced.outcome,
                "verification differed for {name}"
            );
            assert_eq!(
                label(&evaluate(src, &cases::policy(name), true, false)),
                expected.label(),
                "{name}"
            );
        }
        assert_eq!(valid, 15);
    }
    #[test]
    fn score_requires_exact_phase_and_reason() {
        let mut s = Scores::default();
        s.record(Expected::Reject("Overflow"), false, true);
        s.record(Expected::Trap("FuelExhausted"), false, false);
        s.record(Expected::Value("42"), false, true);
        s.record(Expected::Value("42"), false, false);
        assert_eq!(
            (s.rejected, s.trapped, s.missed, s.fp, s.tn),
            (0, 0, 2, 1, 1)
        );
    }
    #[test]
    fn nearest_rank() {
        assert_eq!(percentiles(vec![]), "null");
        assert_eq!(
            percentiles((1..=101).rev().map(f64::from).collect()),
            r#"{"n":101,"p50":51.000,"p95":96.000,"p99":100.000}"#
        );
    }

    #[test]
    fn report_replacement() -> io::Result<()> {
        let path = std::env::temp_dir().join(format!("neurovm-save-{}", std::process::id()));
        fs::create_dir(&path)?;
        let dest = path.join("eval_report.json");
        save(&path, "first")?;
        save(&path, "second")?;
        assert_eq!(fs::read_to_string(&dest)?, "second\n");
        fs::remove_file(&dest)?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("other", &dest)?;
            assert!(save(&path, "third").is_err());
            assert!(!path.join("other").exists());
            fs::remove_file(&dest)?;
        }
        fs::remove_dir(path)
    }
    #[test]
    fn committed_report_tracks_the_corpus() -> Result<(), &'static str> {
        use crate::json::{Json, parse};
        fn number(row: &Json, key: &str) -> Option<u64> {
            if let Json::Num(value) = row.get(key)? {
                value.parse().ok()
            } else {
                None
            }
        }
        let report = parse(include_str!("../benchmarks/eval_report.json")).ok_or("invalid JSON")?;
        let Some(Json::Array { _items: rows }) = report.get("payloads") else {
            return Err("missing payloads");
        };
        assert_eq!(rows.len(), CASES.len());
        assert_eq!(number(&report, "repeats_per_case"), Some(REPEATS as u64));
        let mut executed = 0;
        for (&(name, expected, src), row) in CASES.iter().zip(rows) {
            let r = evaluate(src, &cases::policy(name), true, false);
            assert_eq!(row.string("name"), Some(name));
            assert_eq!(row.string("expected"), Some(expected.label().as_str()));
            assert_eq!(row.string("actual"), Some(label(&r).as_str()));
            for field in ["matched", "warmup_matched", "stable_resources"] {
                assert!(
                    matches!(row.get(field), Some(Json::Bool(true))),
                    "{name}: {field}"
                );
            }
            assert_eq!(number(row, "failed_repeats"), Some(0));
            assert_eq!(number(row, "fuel_used"), Some(r.stats.fuel_used));
            assert_eq!(
                number(row, "peak_mem_bytes"),
                Some(r.stats.peak_mem_bytes as u64)
            );
            executed += usize::from(r.exec_us.is_some());
        }
        for (key, n) in [
            ("verify_us", CASES.len()),
            ("elapsed_us", CASES.len()),
            ("exec_us", executed),
            ("cold_us", CASES.len()),
            ("cold_executed_us", executed),
            ("compile_us", executed),
        ] {
            assert_eq!(
                number(report.get(key).ok_or("missing timings")?, "n"),
                Some((n * REPEATS) as u64)
            );
        }
        Ok(())
    }
}
