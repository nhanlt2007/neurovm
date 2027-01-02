use neurovm::{Backend, Engine, Policy, Resident, vm::Value};

fn modes() -> Vec<Backend> {
    ["interpreter", "jit"]
        .into_iter()
        .filter_map(|s| Backend::parse(s).ok())
        .collect()
}
#[test]
fn policy_and_frames_are_fresh_on_hits() {
    for backend in modes() {
        let mut resident = Resident::new(backend);
        let default = Policy::default();
        for (source, restricted) in [
            (
                "return cap_call(\"math.sin\",0.0);",
                Policy {
                    allow_sin: false,
                    ..Policy::default()
                },
            ),
            (
                "let a=array(8);a[2]=4;return a[2];",
                Policy {
                    max_bytes: 32,
                    ..Policy::default()
                },
            ),
            (
                "fn f()->i64{return 1;}return f();",
                Policy {
                    max_depth: 1,
                    ..Policy::default()
                },
            ),
            (
                "return 42;",
                Policy {
                    max_fuel: 0,
                    ..Policy::default()
                },
            ),
            (
                "while true{}return 0;",
                Policy {
                    strict: true,
                    ..Policy::default()
                },
            ),
        ] {
            assert!(resident.run(source, &default).compile_us.is_some());
            let r = resident.run(source, &restricted);
            let fresh =
                Engine::new(Backend::Interpreter).evaluate(source, &restricted, true, false);
            assert!(r.compile_us.is_none() && r.outcome.is_err());
            assert_eq!(r.outcome, fresh.outcome);
            assert_eq!(r.stats.fuel_used, fresh.stats.fuel_used);
            assert_eq!(r.stats.peak_mem_bytes, fresh.stats.peak_mem_bytes);
            let r = resident.run(source, &default);
            assert!(r.compile_us.is_none() && r.exec_us.is_some());
        }
        for _ in 0..4 {
            assert_eq!(
                resident
                    .run("let a=array(40);a[6]=77;return a[6];", &default)
                    .outcome,
                Ok(Some(Value::Int(77)))
            );
            assert_eq!(
                resident
                    .run("let a=array(40);return a[6];", &default)
                    .outcome,
                Ok(Some(Value::Int(0)))
            );
        }
    }
}
#[test]
fn exact_keys_and_fifo_eviction() {
    for backend in modes() {
        let mut r = Resident::new(backend);
        let policy = Policy::default();
        for i in 0..33 {
            let src = format!("return {i};");
            assert!(r.run(&src, &policy).compile_us.is_some());
            let hit = r.run(&src, &policy);
            assert!(hit.compile_us.is_none());
            assert_eq!(hit.outcome, Ok(Some(Value::Int(i))));
        }
        assert!(r.run("return 1;", &policy).compile_us.is_none());
        assert!(r.run("return 0;", &policy).compile_us.is_some());
        assert!(r.run("return 0; ", &policy).compile_us.is_some());
        let long = format!("return 0;{}", " ".repeat(1024));
        for _ in 0..2 {
            assert!(r.run(&long, &policy).compile_us.is_some());
        }
    }
}

#[test]
fn synchronous_reply_commits_eviction_even_on_write_error() {
    for backend in modes() {
        let mut r = Resident::new(backend);
        let p = Policy::default();
        for i in 0..32 {
            assert!(r.run(&format!("return {i};"), &p).compile_us.is_some());
        }
        let mut replies = 0;
        let status: std::io::Result<()> = r.run_with_reply("return 42;", &p, |report| {
            replies += 1;
            assert_eq!(report.outcome, Ok(Some(Value::Int(42))));
            Err(std::io::ErrorKind::BrokenPipe.into())
        });
        assert!(status.is_err());
        assert_eq!(replies, 1);
        let denied = Policy {
            max_fuel: 0,
            ..Policy::default()
        };
        let hit = r.run("return 42;", &denied);
        assert!(hit.compile_us.is_none());
        assert_eq!(hit.outcome.err().map(|e| e.reason), Some("FuelExhausted"));
        assert!(r.run("return 0;", &p).compile_us.is_some());
    }
}

#[test]
fn repeated_evictions_match_fresh_interpreter() {
    for backend in modes() {
        let mut r = Resident::new(backend);
        for i in 0..256 {
            let p = Policy {
                allow_sin: i % 3 != 0,
                max_fuel: if i % 11 == 0 { 2 } else { 100000 },
                max_bytes: if i % 13 == 0 { 16 } else { 4194304 },
                ..Policy::default()
            };
            let src = match i % 7 {
                0 => format!("return {i};"),
                1 => format!("let a=array(7);for j in 0..7{{a[j]=j+{i};}}return a[6];"),
                2 => format!("let a=array(2);for j in 0..2{{a[j+1]={i};}}return 0;"),
                3 => format!("if false{{return {i};}}return 1/0;"),
                4 => format!("return cap_call(\"math.sin\",{i}.0);"),
                5 => format!("fn f(x:i64)->i64{{return {i}/x;}}return f(0);"),
                _ => format!("fn f(x:i64)->i64{{if x>0{{return {i}+x;}}return 0;}}return f(1);"),
            };
            let expected = Engine::new(Backend::Interpreter).evaluate(&src, &p, true, false);
            let actual = r.run(&src, &p);
            assert_eq!(actual.compile_us.is_some(), expected.compile_us.is_some());
            assert_eq!(actual.outcome, expected.outcome, "{src}");
            assert_eq!(actual.stats.fuel_used, expected.stats.fuel_used);
            assert_eq!(actual.stats.peak_mem_bytes, expected.stats.peak_mem_bytes);
        }
    }
}

#[test]
fn parser_reuse_does_not_carry_names_types_or_policy() {
    for backend in modes() {
        let mut resident = Resident::new(backend);
        let policy = Policy::default();
        for _ in 0..3 {
            for source in [
                "fn named()->i64{return 4;}let x=array(8);for i in 0..8{x[i]=i;}return named();",
                "return named();",
                "return 2.5;",
                "return 1/0;",
                "return true;",
                "let broken=;",
                "return x[2];",
                "if false{return cap_call(\"fs.read\",1);}return 1;",
                "let x=array(3);return x[0];",
            ] {
                let actual = resident.run(source, &policy);
                let fresh =
                    Engine::new(Backend::Interpreter).evaluate(source, &policy, true, false);
                assert_eq!(actual.outcome, fresh.outcome);
                assert_eq!(actual.stats.fuel_used, fresh.stats.fuel_used);
                assert_eq!(actual.stats.peak_mem_bytes, fresh.stats.peak_mem_bytes);
            }
        }
    }
}

#[test]
fn nested_trap_preserves_fresh_frame_semantics() {
    for backend in modes() {
        let mut resident = Resident::new(backend);
        let source = "fn spin()->i64{while true{}return 0;}let a=array(64);a[7]=123;return spin();";
        let read = "let a=array(64);return a[7];";
        let normal = Policy::default();
        let small = Policy {
            max_bytes: 128,
            ..Policy::default()
        };
        let limited = Policy {
            max_fuel: 128,
            ..Policy::default()
        };
        for _ in 0..3 {
            let trapped = resident.run(source, &limited);
            assert_eq!(
                trapped.outcome.err().map(|e| e.reason),
                Some("FuelExhausted")
            );
            assert_eq!(trapped.stats.fuel_used, limited.max_fuel);
            assert!(trapped.stats.peak_mem_bytes > 64 * 8 + 80);
            let denied = resident.run(read, &small);
            assert_eq!(
                denied.outcome.err().map(|e| e.reason),
                Some("MemoryQuotaExceeded")
            );
            let fresh = resident.run(read, &normal);
            assert_eq!(fresh.outcome, Ok(Some(Value::Int(0))));
            let expected = Engine::new(Backend::Interpreter).evaluate(read, &normal, true, false);
            assert_eq!(fresh.stats.fuel_used, expected.stats.fuel_used);
            assert_eq!(fresh.stats.peak_mem_bytes, expected.stats.peak_mem_bytes);
        }
    }
}

#[test]
fn lexical_scope_spill_and_shadowing() {
    for backend in modes() {
        let mut resident = Resident::new(backend);
        let p = Policy::default();
        let src = "let a=3;let x=0;
            if true { let a=5;
                if true { let a=7;let b=2;let c=3;let d=4;let e=5;
                    if true { let a=11;
                        if true {let a=13;x=x+a;}
                        x=x+a;}
                    x=x+a+e;}
                if true { let a=17; x=x+a; }
                x=x+a;}
            return x+a;";
        for _ in 0..3 {
            assert_eq!(resident.run(src, &p).outcome, Ok(Some(Value::Int(61))));
            for bad in [
                "if true {if true {let b=9;} if true {return b;}}return 0;",
                "if true {if true {if true {let b=9;} if true {return b;}}}return 0;",
                "return e;",
                "for i in 0..1 {let n=i;}return i;",
            ] {
                assert!(resident.run(bad, &p).outcome.is_err());
            }
        }
    }
}
