//! Environment-variable overrides for Osaka's property and band tests
//! (mirrors `dessplay_core::test_support` without a workspace dep).

pub(crate) fn proptest_cases(default: u32) -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

pub(crate) fn census_band_seeds(default: u64) -> u64 {
    std::env::var("CENSUS_BAND_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(default)
}
