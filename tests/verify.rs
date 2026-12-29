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
