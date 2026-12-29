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
        "let i=4;while i>0 { i=i-1; } return i;",
        "let i=0;while i<2 {for j in -3..2 {} i=i+1;}return i;",
        "fn f(x:i64)->i64{while x>0{x=x-1;}return x;}return f(3)+f(2);",
        "let x=0;while x<10 {x=x+1;if x==4{return x;}}return 0;",
        "let i=10;while i>0{i=i*1;}return i;",
        "for i in -3..20 {} return 1;",
        "for i in -9223372036854775808..9223372036854775807{}return 1;",
    ] {
        let mut fast = Engine::new(Backend::Interpreter);
        let mut single = Engine::new(Backend::Interpreter);
        #[cfg(feature = "jit")]
        let mut native = Engine::new(Backend::Jit);
        for fuel in 0..121 {
            let policy = Policy {
                max_fuel: fuel,
                ..Policy::default()
            };
            let expected = single.evaluate(src, &policy, true, true);
            assert!(expected.exec_us.is_some(), "{src}");
            same(&fast.evaluate(src, &policy, true, false), &expected);
            #[cfg(feature = "jit")]
            same(&native.evaluate(src, &policy, true, false), &expected);
        }
    }
}
#[cfg(feature = "jit")]
#[test]
fn native_step_parity() {
    let mut fast = Engine::new(Backend::Jit);
    let mut traced = Engine::new(Backend::Jit);
    let mut optimizing = Engine::new(Backend::Cranelift);
    let mut reference = Engine::new(Backend::Interpreter);
    for src in [
        include_str!("edge_cases_v2/33_loop_relational_safe.nvm"),
        include_str!("payloads/06_factorial.nvm"),
        "fn rem(x:i64)->i64{return x % 3;}return rem(-17);",
        "fn div(x:i64)->i64{return x / 3;}return div(-17);",
        "fn div(x:f64)->f64{return (x-1.0)*1.5/3.0;}return div(-9.0);",
        "let a=array(3); a[1]=3; return a[a[1]];",
        "let a=array(3); a[1]=3; a[a[1]]=1; return 2;",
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
            same(&a, &fast.evaluate(src, &policy, true, false));
            same(&a, &optimizing.evaluate(src, &policy, true, false));
            let b = traced.evaluate(src, &policy, true, true);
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

#[cfg(feature = "jit")]
#[test]
fn native_comparisons() {
    let policy = Policy::default();
    for op in ["<", "<=", ">", ">=", "==", "!="] {
        for (lhs, rhs) in [
            ("-9", "7"),
            ("7", "-9"),
            ("7", "7"),
            ("-0.0", "0.0"),
            ("-3.5", "2.0"),
            ("2.0", "-3.5"),
        ] {
            let src = format!("return {lhs} {op} {rhs};");
            let r = neurovm::evaluate(&src, &policy, true, false);
            assert!(r.outcome.is_ok(), "{src}");
            same(
                &r,
                &Engine::new(Backend::Jit).evaluate(&src, &policy, true, false),
            );
        }
    }
}

#[test]
fn addressable_arrays_are_zeroed_on_reuse() {
    let policy = Policy {
        max_fuel: 600_000,
        ..Policy::default()
    };
    let src = "let a=array(524260);let old=a[524259];a[524259]=9;return old;";
    for backend in [
        Backend::Interpreter,
        #[cfg(feature = "jit")]
        Backend::Jit,
    ] {
        let mut engine = Engine::new(backend);
        for _ in 0..2 {
            let r = engine.evaluate(src, &policy, true, false);
            assert_eq!(r.outcome, Ok(Some(neurovm::vm::Value::Int(0))));
            assert!(r.stats.peak_mem_bytes >= 524260 * 8);
        }
        let tighter = Policy {
            max_bytes: 524260 * 8,
            ..policy
        };
        let r = engine.evaluate(src, &tighter, true, false);
        assert_eq!(
            r.outcome.err().map(|e| e.reason),
            Some("MemoryQuotaExceeded")
        );
    }
}

#[cfg(feature = "jit")]
#[test]
fn multiple_native_pages_and_cache_replacement() {
    use std::fmt::Write;
    let mut src = String::from("fn f0(x:i64)->i64{return x+1;}");
    for i in 1..48 {
        assert!(write!(src, "fn f{i}(x:i64)->i64{{return f{}(x)+1;}}", i - 1).is_ok());
    }
    let mut jit = Engine::new(Backend::Jit);
    for i in [1, 2, 3, 1] {
        let program = format!("{src} return f47({i});");
        let p = Policy::default();
        let expected = neurovm::evaluate(&program, &p, true, false);
        assert_eq!(expected.outcome, Ok(Some(neurovm::vm::Value::Int(i + 48))));
        let result = jit.evaluate(&program, &p, true, false);
        assert!(result.compile_us.is_some());
        same(&result, &expected);
        let tighter = Policy { max_depth: 5, ..p };
        let r = jit.evaluate(&program, &tighter, true, false);
        assert!(r.compile_us.is_none());
        same(&r, &neurovm::evaluate(&program, &tighter, true, false));
        assert_eq!(r.outcome.err().map(|e| e.reason), Some("DepthExceeded"));
    }
}

#[cfg(feature = "jit")]
#[test]
fn native_constants_cover_signed_immediates_and_sparse_lanes() {
    let mut jit = Engine::new(Backend::Jit);
    let policy = Policy::default();
    for n in [
        0,
        65535,
        65536,
        i32::MAX as i64,
        i32::MAX as i64 + 1,
        i32::MIN as i64,
        i32::MIN as i64 - 1,
        0x1234_0000_5678_0000,
        0x0000_1234_0000_abcd,
        i64::MIN,
        i64::MAX,
    ] {
        let src = format!("return {n};");
        let r = jit.evaluate(&src, &policy, true, false);
        assert_eq!(r.outcome, Ok(Some(neurovm::vm::Value::Int(n))));
        same(&r, &neurovm::evaluate(&src, &policy, true, false));
    }
}
