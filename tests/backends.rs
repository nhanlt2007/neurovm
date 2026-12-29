use neurovm::{Backend, Engine, Policy, Report};
fn same(a: &Report, b: &Report) {
    assert_eq!(a.outcome, b.outcome);
    assert_eq!(a.stats.fuel_used, b.stats.fuel_used);
    assert_eq!(a.stats.peak_mem_bytes, b.stats.peak_mem_bytes);
    assert_eq!(a.exec_us.is_some(), b.exec_us.is_some());
}
#[test]
fn bulk_steps_agree_with_single_stepping() {
    for src in [
        "while true{}return 0;",
        "let i=10;while i>0{i=i*1;}return i;",
        "for i in -3..20 {} return 1;",
        "for i in -9223372036854775808..9223372036854775807{}return 1;",
    ] {
        let mut fast = Engine::new(Backend::Interpreter);
        let mut single = Engine::new(Backend::Interpreter);
        for fuel in 0..121 {
            let policy = Policy {
                max_fuel: fuel,
                ..Policy::default()
            };
            same(
                &fast.evaluate(src, &policy, true, false),
                &single.evaluate(src, &policy, true, true),
            );
        }
    }
}
#[cfg(feature = "jit")]
#[test]
fn native_step_parity() {
    let mut fast = Engine::new(Backend::Jit);
    let mut reference = Engine::new(Backend::Interpreter);
    for src in [
        include_str!("edge_cases_v2/33_loop_relational_safe.nvm"),
        include_str!("payloads/06_factorial.nvm"),
        include_str!("payloads/03_binary_search.nvm"),
        "fn rem(x:i64)->i64{return x % -1;}return rem(-9223372036854775808);",
        "fn div(x:i64)->i64{return x / -1;}return div(-9223372036854775808);",
        "fn mul(x:i64)->i64{return x*3;}return mul(-9223372036854775808);",
        "fn add(x:i64)->i64{return x+1;}return add(9223372036854775807);",
        "fn sub(x:i64)->i64{return x-1;}return sub(-9223372036854775808);",
        "fn div(x:f64)->f64{return 3.0/x;}return div(-0.0);",
        "let a=array(2);a[0]=-1;a[a[0]]=42;return 0;",
        "let x=cap_call(\"math.sin\",0.0);return (x+2.0)%1.5;",
        "let a=array(4);let b=true;for i in 0..4{a[i]=i;b=b && (a[i]==i);}return b;",
        "while true{}return 1;",
    ] {
        for fuel in [0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 15, 20, 31, 62, 99, 150, 1200] {
            let policy = Policy {
                max_fuel: fuel,
                ..Policy::default()
            };
            let a = reference.evaluate(src, &policy, true, true);
            let b = fast.evaluate(src, &policy, true, true);
            same(&a, &b);
            assert_eq!(a.stats.steps, b.stats.steps);
        }
    }
}
#[cfg(feature = "jit")]
#[test]
fn cache_never_caches_authorization() {
    let mut engine = Engine::new(Backend::Jit);
    let source = "return cap_call(\"math.sin\",1.0);";
    let mut p = Policy::default();
    assert!(engine.evaluate(source, &p, true, false).outcome.is_ok());
    p.allow_sin = false;
    let r = engine.evaluate(source, &p, true, false);
    assert_eq!(
        r.outcome.err().map(|e| e.reason),
        Some("UnauthorizedCapability")
    );
    assert!(r.exec_us.is_none());
}
