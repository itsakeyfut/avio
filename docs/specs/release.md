# Release process

How the workspace's crates are released. `.github/workflows/release.yml` implements it, and the
scripts under `.github/scripts/` hold each rule. `test-release-scripts.sh` tests those scripts in
CI on every pull request.

## Who releases

- Only the repository owner releases. A release run started or re-run by anyone else stops before
  anything is built or published, and the job that publishes checks this again.
- Publishing waits for the owner's approval in the `crates-io` environment, whose deployments are
  limited to `release-*` branches.

## Versions and branches

- The version is `[workspace.package].version` in `Cargo.toml`, and every crate has that version.
  The internal crates' entries in `[workspace.dependencies]` carry it too. The repository's `v*` tags
  record which versions have been released.
- Each version to be released gets a `release-<x.y.z>` branch. A new minor version branches from
  `main`; a patch version branches from the branch of the last version released in its line
  (`release-0.19.0` for `0.19.1`).
- The version number and the `CHANGELOG.md` section are written on the release branch. Every other
  fix goes into `main` first through a pull request and is cherry-picked onto the release branch.
  A fix that reached only the release would be missing from the next version.

## Release candidates

- Before a final release, release candidates `<x.y.z>-rc.<n>` are released, starting at `rc.1` and
  going up by one. When a candidate turns up something to fix, the fix is taken in and the next
  candidate is released.
- The release branch's `CHANGELOG.md` holds one section for the version, headed
  `## [<x.y.z>-rc.<n>]` to match the candidate being released. A fix taken in is added to it.
- A candidate is tagged `v<x.y.z>-rc.<n>` and published as a GitHub pre-release whose notes are the
  section. It is **not** published to crates.io: a version there cannot be withdrawn, and every
  candidate would leave one behind for every crate. To try a candidate, depend on the tag through
  git.
- When nothing is left to fix, the final release is the last candidate with `-rc.<n>` taken off the
  version and the section's heading changed to `## [<x.y.z>]`.

## Running a release

```text
gh workflow run release.yml --ref release-0.19.0
```

- After approval, a final release is published to crates.io first, then tagged, then given its
  GitHub release. A candidate is tagged, then given its GitHub release.
- A run that stops partway is run again on the same commit of the same branch, and continues from
  what has not finished. A tag of this version on this commit whose GitHub release is not yet
  published is taken as that unfinished run.
- A final release becomes the latest GitHub release only when it is higher than every final already
  released. An older line's patch is published as not the latest.

## What stops a release before anything is published

- The branch is not named `release-<x.y.z>`.
- The version is neither `x.y.z` nor `x.y.z-rc.n`, or its `x.y.z` differs from the branch's. Each
  part is a decimal number of at most nine digits without a leading zero, and `n` is 1 or more.
- `CHANGELOG.md` has no section for the version, or the section is empty.
- The release line already has a final release at or above this version.
- A candidate's number is not the one after the last candidate released for the version.
- A final release has no candidate before it, or the last candidate's GitHub release is not
  published.
- A file other than `CHANGELOG.md` differs between the final release's commit and the last
  candidate's tag, except that `Cargo.toml` may differ by the candidate's version written as the
  final's. A fix taken in after the last candidate must not reach a final release untried.
- A tag of a release's form with a part longer than nine digits exists, so that no released version
  is overlooked. Tags of other forms are not counted as releases.

## Publishing safely

- The crates are packaged and built in a job that holds no credential. The job that publishes does
  not build anything: release-plz is its official release binary, checked against a SHA-256 written
  in the workflow before it runs.
- Every action a workflow uses is pinned to a full commit SHA, checked in CI by
  `check-pinned-actions.sh`.
- Publishing to crates.io uses Trusted Publishing and holds no token. Trusted Publishing cannot
  publish a crate's first version, so before a final release that adds a crate, the owner puts a
  token that can publish new crates in the `crates-io` environment's `CARGO_REGISTRY_TOKEN`, runs
  the release, then sets the new crate up for Trusted Publishing and deletes the token.

## After a final release

- The owner brings the release's `CHANGELOG.md` section back to `main` through a pull request, with
  the version number when the release is higher than every final already released. Candidate
  numbers and candidate headings do not go into `main`.
- Between releases, `main` holds the version of the highest final release.
