use std::panic::{AssertUnwindSafe, RefUnwindSafe, catch_unwind, resume_unwind};
use std::process::{ExitCode, Termination};

use crate::scheduler::TestScheduler;
use crate::seeds::calculate_seeds;

/// Runs a `#[frosh::test]` body across configured seeds and retries, invoking
/// `on_fail_fn` and reporting the failing seed when running multiple seeds.
// [spec:frosh:req:testing.macro]
pub fn run_test(
    num_iterations: usize,
    explicit_seeds: &[u64],
    max_retries: usize,
    test_fn: &mut (dyn RefUnwindSafe + Fn(TestScheduler, u64)),
    on_fail_fn: Option<fn()>,
) {
    let (seeds, is_multiple_runs) = calculate_seeds(num_iterations as u64, explicit_seeds);

    for seed in seeds {
        let mut attempt = 0usize;
        loop {
            if is_multiple_runs {
                eprintln!("seed = {seed}");
            }
            let result = catch_unwind(AssertUnwindSafe(|| {
                let scheduler = TestScheduler::new(seed);
                test_fn(scheduler.clone(), seed);
                scheduler.end_test();
            }));

            match result {
                Ok(()) => break,
                Err(error) => {
                    if attempt < max_retries {
                        eprintln!("attempt {attempt} failed, retrying");
                        attempt += 1;
                        std::mem::forget(error);
                    } else {
                        if is_multiple_runs {
                            eprintln!("failing seed: {seed}");
                            eprintln!("Re-run this seed with SEED={seed}");
                        }
                        if let Some(on_fail) = on_fail_fn {
                            on_fail();
                        }
                        resume_unwind(error);
                    }
                }
            }
        }
    }
}

/// Converts a non-success [`Termination`] (such as `Err(...)`) into a panic so
/// `run_test` can retry it, report the failing seed, and invoke `on_failure`.
pub fn assert_test_result<T: Termination>(result: T) {
    if result.report() != ExitCode::SUCCESS {
        panic!("test returned a failing Termination result");
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{assert_test_result, run_test};

    static FAIL_HOOK_HITS: AtomicUsize = AtomicUsize::new(0);

    fn record_failure() {
        FAIL_HOOK_HITS.fetch_add(1, Ordering::SeqCst);
    }

    // [spec:frosh:req:testing.macro/test]
    #[test]
    fn runner_sweeps_seeds_retries_and_reports_result_errors() -> Result<(), String> {
        struct Report {
            seen_seeds: Vec<u64>,
            retry_attempts: usize,
            err_panicked: bool,
            fail_hook_called: bool,
            rng_deterministic: bool,
        }

        fn produce() -> Report {
            let seen = std::sync::Mutex::new(Vec::new());
            run_test(
                1,
                &[3, 9],
                0,
                &mut |_scheduler, seed| {
                    seen.lock().unwrap().push(seed);
                },
                None,
            );
            let seen_seeds = seen.into_inner().unwrap();

            let attempts = AtomicUsize::new(0);
            run_test(
                1,
                &[0],
                2,
                &mut |_scheduler, _seed| {
                    let n = attempts.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        panic!("transient failure");
                    }
                },
                None,
            );
            let retry_attempts = attempts.load(Ordering::SeqCst);

            let before_hook = FAIL_HOOK_HITS.load(Ordering::SeqCst);
            let err_panicked = catch_unwind(AssertUnwindSafe(|| {
                run_test(
                    1,
                    &[5],
                    0,
                    &mut |_scheduler, _seed| {
                        assert_test_result(Err::<(), &str>("bad"));
                    },
                    Some(record_failure),
                );
            }))
            .is_err();
            let fail_hook_called = FAIL_HOOK_HITS.load(Ordering::SeqCst) > before_hook;

            use rand::{Rng as _, SeedableRng as _};
            let a: u64 = rand::rngs::StdRng::seed_from_u64(123).random();
            let b: u64 = rand::rngs::StdRng::seed_from_u64(123).random();

            Report {
                seen_seeds,
                retry_attempts,
                err_panicked,
                fail_hook_called,
                rng_deterministic: a == b,
            }
        }

        fn assert_report(
            Report {
                seen_seeds,
                retry_attempts,
                err_panicked,
                fail_hook_called,
                rng_deterministic,
            }: Report,
        ) -> Result<(), String> {
            if seen_seeds != [3, 9] {
                return Err(format!("expected seeds [3, 9], got {seen_seeds:?}"));
            }
            if retry_attempts != 2 {
                return Err(format!(
                    "expected 2 attempts with retry, got {retry_attempts}"
                ));
            }
            if !err_panicked || !fail_hook_called {
                return Err(format!(
                    "expected Err termination to panic and invoke on_failure: panicked={err_panicked}, hook={fail_hook_called}"
                ));
            }
            if !rng_deterministic {
                return Err("seed_rng produced non-deterministic output".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }
}
