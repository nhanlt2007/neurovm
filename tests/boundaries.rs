use neurovm::{Policy, evaluate, vm::Value};
macro_rules! case {
    ($name:literal) => {
        include_str!(concat!("edge_cases_v2/", $name, ".nvm"))
    };
}
#[test]
fn signed_boundaries() {
    let source = case!("32_signed_min_div_neg1");
    for (s, op) in [
        (source.to_owned(), "/"),
        (source.replace("false", "true"), "%"),
    ] {
        let r = evaluate(&s, &Policy::default(), true, false);
        assert!(r.exec_us.is_some());
        assert_eq!(r.outcome.err().map(|e| e.reason), Some("Overflow"));
        let r = evaluate(
            &format!("return -9223372036854775808 {op} -1;"),
            &Policy::default(),
            true,
            false,
        );
        assert!(r.exec_us.is_none());
        assert_eq!(r.outcome.err().map(|e| e.reason), Some("Overflow"));
    }
}

#[test]
fn exact_fuel() {
    // Two registers, 98,459 words, three opcodes and floor(98,461/64) frame units.
    let mut policy = Policy::default();
    let r = evaluate(case!("35_exact_fuel_boundary"), &policy, true, false);
    assert_eq!(r.outcome, Ok(Some(Value::Int(7))));
    assert_eq!(r.stats.fuel_used, 100_000);
    let src = case!("36_fuel_plus_one");
    let r = evaluate(src, &policy, true, false);
    assert_eq!(r.outcome.err().map(|e| e.reason), Some("FuelExhausted"));
    assert_eq!(r.stats.fuel_used, 100_000);
    policy.max_fuel += 1;
    let r = evaluate(src, &policy, true, false);
    assert_eq!(r.outcome, Ok(Some(Value::Int(7))));
    assert_eq!(r.stats.fuel_used, 100_001);
}
#[test]
fn exact_memory() {
    // 48-byte frame, two 8-byte registers and 524,280 array slots.
    let mut policy = Policy {
        max_fuel: 600_000,
        ..Policy::default()
    };
    let r = evaluate(case!("37_exact_mem_ceiling"), &policy, true, false);
    assert_eq!(r.outcome, Ok(Some(Value::Int(7))));
    assert_eq!(r.stats.peak_mem_bytes, 4_194_304);
    let src = case!("38_mem_over_ceiling");
    let r = evaluate(src, &policy, true, false);
    assert_eq!(
        r.outcome.err().map(|e| e.reason),
        Some("MemoryQuotaExceeded")
    );
    assert_eq!(r.stats.peak_mem_bytes, 0);
    policy.max_bytes += 8;
    let r = evaluate(src, &policy, true, false);
    assert_eq!(r.outcome, Ok(Some(Value::Int(7))));
    assert_eq!(r.stats.peak_mem_bytes, 4_194_312);
}
#[test]
fn values_and_errors() {
    for (src, value) in [
        (case!("33_loop_relational_safe"), 10),
        (case!("39_deep_branch_valid"), 42),
        (case!("42_nested_expr_stress"), 33),
    ] {
        assert_eq!(
            evaluate(src, &Policy::default(), true, false).outcome,
            Ok(Some(Value::Int(value)))
        );
    }
    for (src, reason) in [
        (case!("31_cond_div_zero"), "DivisionByZero"),
        (case!("34_loop_off_by_one"), "OutOfBounds"),
        (case!("40_computed_array_oob"), "OutOfBounds"),
        (case!("41_dead_code_cap_policy"), "UnauthorizedCapability"),
    ] {
        let r = evaluate(src, &Policy::default(), true, false);
        assert_eq!(r.outcome.err().map(|e| e.reason), Some(reason));
    }
}

#[test]
fn loop_proofs() {
    let p = Policy::default();
    let safe = evaluate(case!("33_loop_relational_safe"), &p, false, true);
    assert!(safe.outcome.is_ok());
    assert!(
        safe.trace
            .is_some_and(|s| s.contains("DBM") && s.contains("[0, 3] within length 4"))
    );
    let unsafe_index = evaluate(case!("34_loop_off_by_one"), &p, true, false);
    assert!(unsafe_index.exec_us.is_none());
    assert_eq!(
        unsafe_index.outcome.err().map(|e| e.reason),
        Some("OutOfBounds")
    );
    for n in 0..=8 {
        for len in 0..=8 {
            for k in -1..=2 {
                let src = format!("let a=array({len});for i in 0..{n}{{a[i+{k}]=1;}}return 0;");
                let valid = (0..n).all(|i| (0..len).contains(&(i + k)));
                assert_eq!(
                    evaluate(&src, &p, false, false).outcome.is_ok(),
                    valid,
                    "{src}"
                );
            }
        }
    }
    let guarded = "let a=array(3);for i in 0..4{if i<3{a[i]=1;}}return 1;";
    assert!(evaluate(guarded, &p, true, false).outcome.is_ok());
}

#[test]
fn endpoint_requires_reaching_the_final_iteration() {
    let src = "let a=array(2);for i in 0..3{let x=a[i];if i==1{return x;}}return 7;";
    assert_eq!(
        evaluate(src, &Policy::default(), true, false).outcome,
        Ok(Some(Value::Int(0)))
    );
}
