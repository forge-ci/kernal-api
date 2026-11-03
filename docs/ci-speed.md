# CI feedback budget

Ordinary pull requests and merge groups run minimal CI: Python checks,
formatting, the default Rust facade tests and the boundary Dylints. The queue
validates its exact merge commit and requires the aggregate `CI summary`.
Main pushes retain minimal validation and the single cache writers.

Full native builds, all-feature tests and platform proofs run nightly at
08:23 UTC using the default branch SHA. `ci-test` opts a PR into extended tests;
`ci-full` opts into the full matrix and remains required for platform, target,
ABI or toolchain changes. No jobs are allowed to fail silently.

Releases require an explicit full CI dispatch with `candidate_sha`, then a
successful `Full coverage` for that exact SHA before publication. A nightly
run or a routine green check cannot authorize a release.

This follows [obs-rust's reduced PR and queue policy](https://github.com/obs-rust/obs-studio/blob/master/.github/workflows/build-project.yaml)
and [scheduled full coverage](https://github.com/obs-rust/obs-studio/blob/master/.github/workflows/scheduled.yaml).

Measure routine feedback from workflow creation until completion, including
runner queues and setup. Use successful completed first-attempt `CI` runs for
ordinary PRs and merge groups after the policy change; report the sample size,
run links and arithmetic mean separately from opt-in full and nightly runs.
The target is below 600 seconds; failed or cancelled runs are reported
separately and must not be treated as fast successful validation.
