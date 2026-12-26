use std::env;

/// Returns the seeds a test run executes with, in order, and whether more than
/// one seed will run.
///
/// With `SEED` set, runs `SEED..SEED + iterations` and ignores `explicit_seeds`.
/// Otherwise runs `0..iterations` followed by `explicit_seeds`, except that the
/// default single iteration is omitted when `explicit_seeds` is non-empty.
/// `ITERATIONS` overrides `iterations`.
pub fn calculate_seeds(
    iterations: u64,
    explicit_seeds: &[u64],
) -> (impl Iterator<Item = u64> + '_, bool) {
    let iterations = env::var("ITERATIONS")
        .ok()
        .map(|var| {
            var.parse::<u64>()
                .unwrap_or_else(|err| panic!("invalid ITERATIONS value `{var}`: {err}"))
        })
        .unwrap_or(iterations);

    let env_seed = env::var("SEED").ok().map(|seed| {
        seed.parse::<u64>()
            .unwrap_or_else(|err| panic!("invalid SEED value `{seed}`: {err}"))
    });

    let iter = compute_seeds(iterations, explicit_seeds, env_seed);
    let is_multiple_runs = iter.clone().nth(1).is_some();
    (iter, is_multiple_runs)
}

pub(crate) fn compute_seeds(
    iterations: u64,
    explicit_seeds: &[u64],
    env_seed: Option<u64>,
) -> impl Iterator<Item = u64> + Clone + '_ {
    let (iterations_range, explicit_seeds) = match env_seed {
        Some(env_seed) => (env_seed..env_seed.saturating_add(iterations), &[][..]),
        None if iterations == 1 && !explicit_seeds.is_empty() => (0..0, explicit_seeds),
        None => (0..iterations, explicit_seeds),
    };
    iterations_range.chain(explicit_seeds.iter().copied())
}

#[cfg(test)]
mod tests {
    use super::compute_seeds;

    fn collect(iterations: u64, explicit_seeds: &[u64], env_seed: Option<u64>) -> Vec<u64> {
        compute_seeds(iterations, explicit_seeds, env_seed).collect()
    }

    #[test]
    fn seeds_follow_iterations_explicit_seeds_and_env_seed() -> Result<(), String> {
        let cases = [
            (collect(1, &[], None), vec![0]),
            (collect(3, &[], None), vec![0, 1, 2]),
            (collect(1, &[10, 20], None), vec![10, 20]),
            (collect(2, &[10], None), vec![0, 1, 10]),
            (collect(1, &[10], Some(7)), vec![7]),
            (collect(3, &[10], Some(7)), vec![7, 8, 9]),
        ];
        for (actual, expected) in cases {
            if actual != expected {
                return Err(format!("expected {expected:?}, got {actual:?}"));
            }
        }
        Ok(())
    }
}
