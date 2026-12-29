use neurovm::{Policy, evaluate, vm::Value};
#[test]
fn accounting_boundaries() {
    let src = "fn id(x:i64)->i64{return x;} return id(42);";
    let r = evaluate(src, &Policy::default(), true, false);
    assert_eq!(r.outcome, Ok(Some(Value::Int(42))));
    let mut p = Policy {
        max_bytes: r.stats.peak_mem_bytes,
        max_fuel: r.stats.fuel_used,
        max_depth: 2,
        ..Policy::default()
    };
    assert_eq!(evaluate(src, &p, true, false).outcome, r.outcome);
    p.max_depth = 1;
    assert_eq!(
        evaluate(src, &p, true, false)
            .outcome
            .err()
            .map(|e| e.reason),
        Some("DepthExceeded")
    );
    p.max_depth = 2;
    p.max_bytes -= 1;
    assert_eq!(
        evaluate(src, &p, true, false)
            .outcome
            .err()
            .map(|e| e.reason),
        Some("MemoryQuotaExceeded")
    );
    p.max_bytes += 1;
    p.max_fuel -= 1;
    assert_eq!(
        evaluate(src, &p, true, false)
            .outcome
            .err()
            .map(|e| e.reason),
        Some("FuelExhausted")
    );
}
#[test]
fn deny_sine_even_in_dead_code() {
    let p = Policy {
        allow_sin: false,
        ..Policy::default()
    };
    let r = evaluate(
        "if false { return cap_call(\"math.sin\",1.0); } return 0.0;",
        &p,
        true,
        false,
    );
    assert_eq!(
        r.outcome.err().map(|e| e.reason),
        Some("UnauthorizedCapability")
    );
    assert!(r.exec_us.is_none());
}
#[test]
fn malformed_and_deep_inputs() {
    let p = Policy::default();
    for src in [
        "(".repeat(70000),
        format!("return {}1;", "!".repeat(4000)),
        "if true {".repeat(5000),
        "return f(".into(),
        "return cap_call(\"".into(),
        "return 𝟜;".into(),
    ] {
        assert!(evaluate(&src, &p, true, false).outcome.is_err());
    }
    let src = include_str!("payloads/03_binary_search.nvm");
    for at in 0..src.len() {
        let _ = evaluate(&src[..at], &p, true, false);
    }
}
#[test]
fn frozen_range_and_reinitialized_arrays() {
    let source =
        "let n=3;let sum=0;for i in 0..n{n=0;let a=array(1);sum=sum+a[0]+1;a[0]=42;}return sum;";
    assert_eq!(
        evaluate(source, &Policy::default(), true, false).outcome,
        Ok(Some(Value::Int(3)))
    );
}
