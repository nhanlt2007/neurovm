#![allow(clippy::unwrap_used)]
use neurovm::{Policy, evaluate, vm::Value};
#[test]
fn static_faults() {
    for (src, reason) in [
        ("let a=array(2);return a[1+1];", "OutOfBounds"),
        ("let a=array(0);a[0]=3;return 2;", "OutOfBounds"),
        ("return 9/(3-3);", "DivisionByZero"),
        ("return 1.0/(-0.0);", "DivisionByZero"),
        ("return 9223372036854775807+1;", "Overflow"),
        ("return cap_call(\"fs.read\",1);", "UnauthorizedCapability"),
        (
            "fn f(x:i64)->i64{if x<0{let a=array(2);return a[x];}return 2;}return f(1);",
            "OutOfBounds",
        ),
    ] {
        let r = evaluate(src, &Policy::default(), true, true);
        assert_eq!(r.exec_us, None);
        let e = r.outcome.unwrap_err();
        assert_eq!(e.reason, reason);
        assert!(e.register.is_some() && e.abstract_interval.is_some());
    }
}
#[test]
fn loops() {
    let p = Policy {
        strict: true,
        ..Policy::default()
    };
    for src in [
        "while true{}return 0;",
        "let i=0;while i<5{if false{i=i+1;}}return i;",
        "let i=0;while i<4{i=0;i=i+1;}return i;",
        "fn f()->i64{return f();}return f();",
    ] {
        assert_eq!(
            evaluate(src, &p, false, false).outcome.unwrap_err().reason,
            "UnboundedLoop"
        )
    }
    for src in [
        "let i=0;while i<5{i=i+1;}return i;",
        "let i=0;for x in 0..5{i=i+1;}return i;",
    ] {
        assert_eq!(
            evaluate(src, &p, true, false).outcome,
            Ok(Some(Value::Int(5)))
        )
    }
}
#[test]
fn runtime_fallback() {
    let r = evaluate(
        "let a=array(1);return 1/a[0];",
        &Policy::default(),
        true,
        false,
    );
    assert!(r.exec_us.is_some());
    assert_eq!(r.outcome.unwrap_err().reason, "DivisionByZero")
}
#[test]
fn type_errors_and_unreachable_paths() {
    for src in [
        "return 1+true;",
        "let a=1;a=2.0;return a;",
        "if true{return 1;}return false;",
        "let a=array(1);return a[false];",
    ] {
        assert!(
            evaluate(src, &Policy::default(), false, false)
                .outcome
                .is_err()
        )
    }
    assert!(
        evaluate(
            "if false{return 1/0;}return 1;",
            &Policy::default(),
            false,
            false
        )
        .outcome
        .is_ok()
    );
}

#[test]
fn correlated_operands_and_remainders() {
    for src in [
        "fn f(x:i64)->i64{if x!=x{return 4/0;}return x;}return f(4);",
        "fn f(x:i64)->i64{if x%3>2{return 4/0;}return x;}return f(4);",
        "fn f(x:i64)->i64{if x<0{return 1;}if x!=0{if x==0{return 1/0;}}return x;}return f(4);",
    ] {
        assert_eq!(
            evaluate(src, &Policy::default(), true, false).outcome,
            Ok(Some(Value::Int(4)))
        );
    }
    for src in [
        "fn f(x:i64)->i64{return 1/(x-x);}return f(3);",
        "fn f(x:i64)->i64{return 1/(x%1);}return f(3);",
    ] {
        let r = evaluate(src, &Policy::default(), true, false);
        assert!(r.exec_us.is_none());
        assert_eq!(r.outcome.err().map(|e| e.reason), Some("DivisionByZero"));
    }
}

#[test]
fn a_later_predecessor_can_restore_a_normal_successor() {
    let src = "fn f(x:bool)->i64{let d=0;if x{d=2;}return 10/d;}return f(true);";
    assert_eq!(
        evaluate(src, &Policy::default(), true, false).outcome,
        Ok(Some(Value::Int(5)))
    );
    let trap = evaluate(
        &src.replace("f(true)", "f(false)"),
        &Policy::default(),
        true,
        false,
    );
    assert!(trap.exec_us.is_some());
    assert_eq!(trap.outcome.err().map(|e| e.reason), Some("DivisionByZero"));
}
#[test]
fn negation_preserves_signed_zero() {
    let r = evaluate("let v=0.0;return -v;", &Policy::default(), true, false);
    assert!(matches!(r.outcome,Ok(Some(Value::Float(v))) if v.to_bits()==(-0.0_f64).to_bits()));
}

#[test]
fn trace_size_does_not_change_verdict() {
    let mut src = "let sum=0;".to_string();
    src.push_str(&"sum=sum+1;".repeat(290));
    src.push_str("return sum;");
    let plain = evaluate(&src, &Policy::default(), true, false);
    let traced = evaluate(&src, &Policy::default(), true, true);
    assert_eq!(plain.outcome, Ok(Some(Value::Int(290))));
    assert_eq!(plain.outcome, traced.outcome);
    assert!(
        traced
            .trace
            .is_some_and(|s| s.len() <= 1_000_000 && s.ends_with("[trace truncated]\n"))
    );
}

#[test]
fn streaming_parser_keeps_scope_and_eof_checks() {
    let p = neurovm::Policy::default();
    let run = |s: &str| neurovm::evaluate(s, &p, true, false).outcome;
    for source in [
        "let a=0;let b=1;let c=2;let d=3;let a=5;return a;",
        "let a=0;let b=1;let c=2;let d=3;let e=4;let a=5;return a;",
        "if true {let t=7;}return t;",
        "return 1; \"unterminated",
        "return 1; // ok\n\"unterminated",
        "return cap_call(\"math.sin",
    ] {
        assert!(run(source).is_err(), "{source}");
    }
    let src = "let a=1;let b=2;let c=3;let d=4;let e=5;if true{let a=9;e=a;}return a+b+c+d+e;";
    assert_eq!(run(src), Ok(Some(neurovm::vm::Value::Int(19))));
}

#[test]
fn edge_refinement_matches_across_scratch_sizes() {
    for n in 9..20 {
        let body = "x=x+1;".repeat(n);
        let src = format!("let x=0; {body} if x=={n} {{return 1;}} return 1/0;");
        let p = Policy::default();
        let plain = evaluate(&src, &p, true, false);
        assert_eq!(plain.outcome, Ok(Some(Value::Int(1))));
        assert_eq!(plain.outcome, evaluate(&src, &p, true, true).outcome);
    }
}
