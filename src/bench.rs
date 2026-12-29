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
pub fn run() -> io::Result<u8> {
    let policy = Policy::default();
    let (mut tp, mut tn, mut fp, mut missed, mut wrong, mut rejected, mut trapped) =
        (0, 0, 0, 0, 0, 0, 0);
    let (mut verify, mut exec, mut total) = (vec![], vec![], vec![]);
    let mut rows = vec![];
    for &(name, expected, src) in CASES {
        let warm = evaluate(src, &policy, true, false);
        let actual = label(&warm);
        let mut correct = actual == expected;
        let mut timings = vec![];
        for _ in 0..REPEATS {
            let r = evaluate(std::hint::black_box(src), &policy, true, false);
            correct &= label(&r) == expected
                && r.stats.fuel_used == warm.stats.fuel_used
                && r.stats.peak_mem_bytes == warm.stats.peak_mem_bytes;
            verify.push(r.verify_us);
            if let Some(us) = r.exec_us {
                exec.push(us)
            }
            total.push(r.elapsed_us);
            timings.push(r.elapsed_us);
        }
        if !correct {
            wrong += 1
        }
        let bad = expected.contains(':');
        match (bad, warm.outcome.is_err()) {
            (true, true) => {
                tp += 1;
                if warm.exec_us.is_some() {
                    trapped += 1
                } else {
                    rejected += 1
                }
            }
            (true, false) => missed += 1,
            (false, true) => fp += 1,
            (false, false) => tn += 1,
        }
        rows.push(format!(r#"    {{"name":"{name}","expected":{},"actual":{},"matched":{correct},"fuel_used":{},"peak_mem_bytes":{},"elapsed_us":{}}}"#,quote(expected),quote(&actual),warm.stats.fuel_used,warm.stats.peak_mem_bytes,percentiles(timings)));
    }
    let rate = 100.0 * tp as f64 / (tp + missed) as f64;
    let summary = format!(
        r#"{{
  "os":"{}", "arch":"{}", "debug_assertions":{},
  "cases":{}, "warmups_per_case":1, "repeats_per_case":{REPEATS},
  "max_fuel":{}, "max_bytes":{}, "max_depth":{}, "strict_bounded_loops":false,
  "TP":{tp}, "FP":{fp}, "TN":{tn}, "FN":{missed}, "blocked_pct":{rate:.2},
  "static_rejections":{rejected}, "runtime_traps":{trapped}, "mismatches":{wrong},
  "verify_us":{},
  "exec_us":{},
  "elapsed_us":{},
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
        percentiles(verify),
        percentiles(exec),
        percentiles(total),
        rows.join(",\n")
    );
    fs::create_dir_all("benchmarks")?;
    fs::write("benchmarks/eval_report.json", format!("{summary}\n"))?;
    writeln!(io::stdout(), "{summary}")?;
    Ok(u8::from(wrong != 0))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn corpus() {
        assert_eq!(CASES.len(), 30);
        for &(name, expected, src) in CASES {
            assert_eq!(
                label(&evaluate(src, &Policy::default(), true, false)),
                expected,
                "{name}"
            )
        }
    }
}
