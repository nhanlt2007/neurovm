//! Deterministic input mutations, independent arithmetic and resource oracles.
//! These cases are intentionally separate from the performance manifest.
use neurovm::{Backend, Policy, Resident, vm::Value};

#[test]
fn replay_and_mutate_boundaries() {
    let policy = Policy::default();
    let mut modes = vec![Backend::Interpreter];
    if let Ok(jit) = Backend::parse("jit") {
        modes.push(jit);
    }
    for mode in modes {
        let mut worker = Resident::new(mode);
        let mut seed = 0x08c0_ffee_u32;
        for i in 0..128 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let n = 1 + (seed % 128) as i64;
            let j = [-1, 0, n - 1, n, n + 1][i % 5];
            let src = include_str!("corpus/oob.txt")
                .replace("array(3)", &format!("array({n})"))
                .replace("=3;", &format!("={j};"));
            let r = worker.run(&src, &policy);
            if (0..n).contains(&j) {
                assert_eq!(r.outcome, Ok(Some(Value::Int(0))), "{src}");
            } else {
                assert_eq!(
                    r.outcome.err().map(|e| e.reason),
                    Some("OutOfBounds"),
                    "{src}"
                );
            }
            let x = (seed % 7) as i64 - 3;
            let src = include_str!("corpus/branch.txt").replace("f(0)", &format!("f({x})"));
            let r = worker.run(&src, &policy);
            if x == 0 {
                assert_eq!(r.outcome.err().map(|e| e.reason), Some("DivisionByZero"));
            } else {
                assert_eq!(
                    r.outcome,
                    Ok(Some(Value::Int(if x > 0 { 7 } else { 17 / x })))
                );
            }
            let src = include_str!("corpus/fuel.txt").replace("array(63)", &format!("array({n})"));
            // Two registers, array clearing, const and return, 64-word frame charge.
            let exact = n as u64 + 3 + (n as u64 + 2) / 64;
            for max_fuel in [exact - 1, exact, exact + 1] {
                let r = worker.run(
                    &src,
                    &Policy {
                        max_fuel,
                        ..policy.clone()
                    },
                );
                assert_eq!(r.stats.fuel_used, max_fuel.min(exact));
                if max_fuel < exact {
                    assert_eq!(r.outcome.err().map(|e| e.reason), Some("FuelExhausted"));
                } else {
                    assert_eq!(r.outcome, Ok(Some(Value::Int(7))));
                }
            }
        }
    }
}
