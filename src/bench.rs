use crate::{cli::value, json::quote};
use neurovm::{Policy, Report, evaluate};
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

fn benchmark() -> (String, usize) {
    let policy = Policy::default();
    let mut scores = Scores::default();
    let mut pool = Timings::default();
    let mut rows = vec![];
    let mut wrong = 0;
    for &(name, oracle, src) in CASES {
        let expected = oracle.label();
        let warm = evaluate(src, &policy, true, false);
        let warm_ok = label(&warm) == expected;
        let mut stable = true;
        let mut times = Timings::default();
        let mut failures = 0;
        let mut any_block = false;
        let mut observation = None;
        for _ in 0..REPEATS {
            let r = evaluate(std::hint::black_box(src), &policy, true, false);
            times.push(&r);
            pool.push(&r);
            let actual = label(&r);
            if actual != expected {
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
        scores.record(oracle, failures == 0, any_block);
        let correct = warm_ok && stable && failures == 0;
        wrong += usize::from(!correct);
        let actual = observation.as_deref().unwrap_or("no samples");
        rows.push(format!(
            r#"    {{"name":"{name}","expected":{},"actual":{},"matched":{correct},"failed_repeats":{failures},"warmup_matched":{warm_ok},"stable_resources":{stable},"fuel_used":{},"peak_mem_bytes":{},{}}}"#,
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
    let summary = format!(
        r#"{{
  "schema_version":2, "os":"{}", "arch":"{}", "debug_assertions":{},
  "cases":{}, "warmups_per_case":1, "repeats_per_case":{REPEATS},
  "max_fuel":{}, "max_bytes":{}, "max_depth":{}, "strict_bounded_loops":false,
  "TP":{tp}, "FP":{fp}, "TN":{tn}, "FN":{missed}, "blocked_pct":{rate:.2},
  "static_rejections":{rejected}, "runtime_traps":{trapped}, "mismatches":{wrong},
  {},
  "payloads":[
{}
  ]
}}"#,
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
pub fn run() -> io::Result<u8> {
    let (summary, wrong) = benchmark();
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
        assert_eq!(CASES.len(), 30);
        let mut names = BTreeSet::new();
        let mut sources = BTreeSet::new();
        let mut valid = 0;
        for &(name, expected, src) in CASES {
            assert!(names.insert(name) && sources.insert(src));
            valid += usize::from(matches!(expected, Expected::Value(_)));
            assert_eq!(
                label(&evaluate(src, &Policy::default(), true, false)),
                expected.label(),
                "{name}"
            );
        }
        assert_eq!(valid, 10);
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
            let r = evaluate(src, &Policy::default(), true, false);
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
        ] {
            assert_eq!(
                number(report.get(key).ok_or("missing timings")?, "n"),
                Some((n * REPEATS) as u64)
            );
        }
        Ok(())
    }
}
