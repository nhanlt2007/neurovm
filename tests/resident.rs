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
