# APISIX maintenance line of Tokio

This repository carries the changes that Apache APISIX needs on top of released
Tokio versions. It is not a replacement for
[tokio-rs/tokio](https://github.com/tokio-rs/tokio): every change that suits
upstream is proposed there, and a patch is dropped as soon as the base release
contains it.

A maintenance line is one upstream release, recorded in [`BASE`](BASE), plus a
linear series of reviewed patches. Everything in this directory, the
`apisix-*.yml` workflows and [`.github/README.md`](../.github/README.md) exist
only in this repository.

## Status

The line is on standby: it is kept as a fallback, and no further work goes
into it.

- api7/apisix-v4-lab now uses upstream tokio-rs/tokio#8479, the `EventLoop`
  mode, as its default Tokio host instead of a release of this line, since
  api7/apisix-v4-lab#75.
- `apisix-1.54.1-p3` stays as the fallback release. No new release follows
  for now, and the existing tags are kept as they are.
- [`apisix-nightly.yml`](../.github/workflows/apisix-nightly.yml) no longer
  runs on a schedule; run it by hand when needed. Its canary had failed every
  night because the first external I/O patch conflicts with upstream `master`
  ([api7/tokio-rs#11](https://github.com/api7/tokio-rs/issues/11)), which was
  only noise for a line on standby.
- Known problems of the patches on upstream `master`, such as those of
  api7/tokio-rs#11, are closed as not planned. If APISIX goes back to this line,
  reopen them and resolve them in the next [base switch](#switching-the-base).
- Once a Tokio release ships tokio-rs/tokio#8479, the external I/O patches are
  archived.

## Scope

This repository is APISIX's own maintenance line of Tokio: APISIX develops,
verifies and ships its Tokio changes here. This directory, the `apisix-*.yml`
workflows, the `apisix-<version>-p<N>` release tags and the `apisix` commit
scope carry its name on purpose. The maintainers decided to keep the line
that way, and to keep the crates themselves free of APISIX:

- A patch to a workspace crate adds a general capability that any host can
  use, such as letting a host event loop drive a runtime. Its code, tests and
  doc comments do not name APISIX, NGINX or another product, and its tests
  drive the crate through a generic host, such as a Mio poll loop.
- Tests that run Tokio inside NGINX or APISIX belong to the APISIX projects
  that adopt a release, not to this repository (see [Testing](#testing)).
- A patch goes upstream through an `upstream/<topic>` branch based on upstream
  `master`. That branch carries only the crate changes, with commit messages
  written for upstream. The APISIX context, the `Upstream-Status` and
  `Drop-When` trailers and the links to API7 resources stay in this
  repository.

## Branches and tags

| Ref | Content | Rules |
|---|---|---|
| `master` | Mirror of upstream `master` | Never commit to it. |
| `dev` | The current line: the release in `apisix/BASE` and its patch series | Changed only through pull requests. Force-pushed only by a [base switch](#switching-the-base). |
| `apisix/<version>` | A line on base `<version>`, kept while a shipped APISIX release needs it after `dev` moved on, or used as the target of a base switch | Same rules as `dev`. |
| `upstream/<topic>` | A change proposed to tokio-rs/tokio | Based on upstream `master`, carries only the crate changes ([Scope](#scope)), never merged into a line. |
| `apisix-<version>-p<N>` (tags) | A release of the line on base `<version>` | Annotated, created by maintainers, never moved or deleted. |

Name other branches freely, for example `topic/<name>` for pull requests.

## Using a release

Point the root manifest of the final workspace at a release tag. The patch then
applies to the `tokio` dependency of every crate in the build, including
clients such as hyper or redis:

```toml
[patch.crates-io]
tokio = { git = "https://github.com/api7/tokio-rs", tag = "apisix-1.54.1-p1" }
```

- Commit the lockfile, and check that `cargo tree -i tokio` lists a single
  tokio with the source `git+https://github.com/api7/tokio-rs?tag=...`.
- The crate keeps the upstream version number, so the patch applies to every
  `tokio` requirement that the upstream release satisfies. A dependency that
  requires a newer tokio makes Cargo take tokio from crates.io instead and
  warn that the patch was not used.
- Never depend on `dev` or another branch. A base switch rewrites the branch,
  and the locked commit may no longer be fetchable.

## What the line carries

APISIX embeds Tokio in every NGINX worker, and the NGINX event loop drives it.
The `tokio` patches of the line add the external I/O mode that this needs:
`Builder::build_local_with_external_io`, `LocalRuntime::external_io_tick` and
the `tokio::runtime::external_io` module, behind the experimental
`external-io-probe` feature. Tokio registers its sockets with a backend that
the host implements, the host waits for their readiness in its own event loop,
and it runs the runtime in bounded ticks.

- The patches are `Upstream-Status: Pending tokio-rs/tokio#5926`, the upstream
  issue that asks for I/O backends that users supply. They have not been
  proposed upstream yet.
- tokio-rs/tokio#8479 is not the upstream submission of these patches. It is a
  different upstream design: `EventLoop` and `LocalEventLoop`, which the host
  ticks while it watches the epoll file descriptor of Tokio's own I/O driver,
  so that Tokio keeps registering its sockets itself. api7/apisix-v4-lab uses
  it as its default Tokio host since api7/apisix-v4-lab#75, which put this
  line on [standby](#status).
  The patches are dropped when APISIX moves to it or to another upstream
  host-driven runtime, or when the base provides an equivalent external I/O
  backend, as their `Drop-When` trailers say.

APISIX does not use io_uring at all, including the unstable `io-uring` feature
of Tokio: it was tried, but real users could not enable it in production. The
line still keeps Tokio's io-uring support as upstream has it:

- It takes the fixes of its upstream release branch, io_uring fixes included,
  as Backports wherever they do not conflict with its patches, so that its
  files and tests stay as upstream has them.
- Its [checks](#checks) run the io-uring tests that upstream runs, and a patch
  must not break them.

## Patch rules

Every commit after `BASE_COMMIT` is a patch. The
[`check-series.sh`](scripts/check-series.sh) lint checks the rules marked
**(lint)** on every pull request and push, and reviewers check the rest.

1. **Linear history (lint).** Merge commits are rejected; rebase instead.
2. **Subject** `type(scope): description`, in the imperative and without a
   trailing period. Mark a breaking change with `type(scope)!: description`.
   - The lint checks the form, the type, the scope, the length of at most 72
     characters and the missing period. Reviewers check the imperative mood
     and that the scope matches the files the commit changes.
   - Types: `feat`, `fix`, `docs`, `test`, `refactor`, `perf`, `ci`, `build`,
     `chore`, `revert`.
   - Scopes: a workspace member crate listed in the root `Cargo.toml`, such as
     `tokio` or `tokio-util`, for changes to that crate; `workspace` for
     repository-wide upstream files such as the root manifests, `Cargo.lock` or
     the upstream workflows; `apisix` for the files that exist only in this
     repository. A commit or pull request that touches several of these uses
     the scope of its primary change.
3. **Body.** Explain why the change is needed and what it does. The lint
   requires a body, and reviewers judge it.
4. **Trailers (lint)** in the last paragraph:
   - Exactly one `Upstream-Status:`
     - `Pending [reference]`: meant for upstream but not proposed yet; may
       name the upstream issue.
     - `Submitted <reference>`: proposed upstream.
     - `Backport <reference>`: a commit that upstream `master` or a
       `tokio-*.x` branch contains, applied unmodified with
       `git cherry-pick -x`, which keeps its author. A commit that only an
       open upstream pull request has is `Submitted`. The lint requires exactly
       one `(cherry picked from commit <sha>)` line. With `--verify-upstream`
       it fetches the upstream branches and requires that one of them contains
       that commit, and that the backport makes the same change, as compared
       by `git patch-id --verbatim`, with the same author. Upstream often
       brings a fix to a `tokio-*.x` branch with a merge from an older release
       branch, whose own commits do not apply to the newer one. Backport that
       merge with `git cherry-pick -x -m 1`: the lint then compares the
       backport with the merge's change to its first parent. The nightly canary
       skips backports, so the label must be right. An upstream change
       that needs adapting is not a backport: mark it `Inappropriate` with the
       reference, and give it a `Drop-When`. A later upstream change to the
       same code is another Backport, never a fixup.
     - `Inappropriate <reason>`: never proposed, such as CI, documentation or
       APISIX-specific code.

     A reference is `tokio-rs/tokio#123` or a `https://github.com/tokio-rs/tokio/`
     pull request, issue or commit URL.
   - Exactly one `Drop-When:` naming the condition under which the patch can
     be dropped. `Inappropriate` patches may omit it.
5. **Fixups (lint).** To change a patch that is already in the series, add a
   commit made with `git commit --fixup=<patch>`. Its subject is
   `fixup! <subject of the patch>`, it needs no body or trailers, and an
   earlier patch that is not a Backport must have that subject. The next base
   switch folds it into its patch.
6. **Code, tests and documentation together.** A pull request that changes
   behavior adds the tests described in [Testing](#testing) and updates doc
   comments and this guide in the same pull request. Reviewers check this.
7. **Generic crate changes.** The code, tests and doc comments of a patch to a
   workspace crate do not name APISIX, NGINX or another product, as
   [Scope](#scope) requires. Reviewers check this.

For example:

```text
feat(tokio): add a host-driven external I/O mode to `LocalRuntime`

A server that embeds Tokio, such as an Nginx worker, already runs an
event loop: it waits for socket readiness and timers itself, and its
thread cannot block in a runtime's own `epoll_wait`. Let such a host
drive a current-thread `LocalRuntime` instead.

Upstream-Status: Pending tokio-rs/tokio#5926
Drop-When: APISIX moves to an upstream host-driven runtime such as tokio-rs/tokio#8479, or the base provides an equivalent external I/O backend
```

Run the lint locally before pushing:

```sh
apisix/scripts/check-series.sh --verify-upstream
```

## Pull requests

1. Branch from `dev`, or from `apisix/<version>` for a fix to an older line.
2. Open a pull request into that branch and fill in every section of the
   template.
3. The `APISIX CI passed` check must succeed. An approving review is welcome
   but not required: the line has one maintainer, and GitHub does not let the
   author of a pull request approve it. The maintainer who merges checks the
   rules that the lint cannot.
4. Merge with **Rebase and merge** only, so that the reviewed commits land
   unchanged with their trailers. Fold review changes into the pull request's
   commits before merging, or keep them as `fixup!` commits.

## Checks

[`apisix-ci.yml`](../.github/workflows/apisix-ci.yml) runs on pull requests
into, and pushes to, `dev` and `apisix/**`. Upstream `ci.yml` and `loom.yml`
only run on `master` and `tokio-*.x`, so these jobs mirror the subset that
APISIX depends on. The commands follow upstream `ci.yml` at the base, and the
toolchains are pinned as on the release branch of the base, `tokio-1.54.x`.
The Linux x86-64 jobs run on Ubicloud runners, `ubicloud-standard-4`, the
arm64 job on the GitHub-hosted `ubuntu-24.04-arm` runner, and the io_uring
kernel test on the runner that upstream's reusable workflow names:

| Job | What it runs | Upstream counterpart |
|---|---|---|
| patch series | shellcheck and the tests of `apisix/scripts`, then `check-series.sh --verify-upstream` | none |
| fmt | `rustfmt --check` on every Rust file, Rust 1.99 | `ci.yml` fmt |
| clippy | Clippy 1.88 with the stable features and with all features under `tokio_unstable` | `ci.yml` clippy |
| docs | rustdoc with `nightly-2025-10-12` and `-Dwarnings`, with the features of upstream and `external-io-probe` | `ci.yml` docs (Linux) |
| minrust | `cargo check --locked -p tokio --all-features` with Rust 1.85, which also fails on a stale `Cargo.lock` | `ci.yml` minrust on backport branches |
| cargo deny | `cargo deny check bans licenses sources` with cargo-deny 0.22.1 | the policy of `audit.yml` and `pr-audit.yml`, without advisories |
| test tokio full | `cargo test --features full`, Rust 1.99 | `ci.yml` test-tokio-full (Linux) |
| test tokio full --unstable | `full,test-util` under `tokio_unstable`, alone, with `io-uring` and with `external-io-probe` | `ci.yml` test-unstable (Linux), plus the `external-io-probe` run |
| test tokio full --unstable (APISIX toolchain) | `full,test-util,external-io-probe` under `tokio_unstable` with Rust 1.100.0, the toolchain and features of the APISIX runtime build | none |
| test tokio full --unstable (aarch64) | `full,test-util,external-io-probe` under `tokio_unstable` on a native arm64 runner, Rust 1.99 | none: upstream covers aarch64 with emulated cross tests |
| loom | `loom_current_thread`, `runtime::time` and `runtime::io`, with `full,external-io-probe` | `loom.yml` current-thread and time-driver jobs, which use `full` |
| features | `cargo hack check --feature-powerset --depth 2` on the tokio crate with cargo-hack 0.6.46, in the three configurations of upstream | `ci.yml` features, which checks every crate |
| semver | cargo-semver-checks 0.51.0 on the tokio crate against the base release, with `full,test-util` and with `external-io-probe` added | `ci.yml` semver, which compares with the newest release and also checks the other crates |
| check-external-types | cargo-check-external-types 0.3.0 with `nightly-2025-08-06`, with the features of the upstream Linux run and `external-io-probe` | `ci.yml` check-external-types (Linux) |
| miri-lib, miri-test, miri-doc | the unit, integration and doc tests of tokio under Miri with `nightly-2026-08-17` and `external-io-probe`, except the `rt_external_io` tests listed below | `ci.yml` miri-lib, miri-test and miri-doc |
| asan | the tests of every crate under AddressSanitizer with `nightly-2025-10-12` and `external-io-probe` | `ci.yml` asan |
| get latest kernel version, test io_uring on Linux | upstream's `uring-kernel-version-test.yml`, unchanged: the `fs` integration tests and the unit tests with `io-uring` in a QEMU guest, on the latest stable kernel and on 4.19.325, which lacks io_uring | `ci.yml` get-latest-kernel-version and test-io-uring-on-specific-kernel-versions |
| stress test | `simple_echo_tcp` under Valgrind | `stress-test.yml` |
| valgrind | `test-mem` and `test-process-signal` under Valgrind | `ci.yml` valgrind |
| test hyper, test Quinn | hyper v1.13.0 and Quinn 0.11.12, after checking that every crate resolves tokio to this repository | `ci.yml` test-hyper and test-quinn (Linux), which take the nearest tag and do not check where tokio resolves |
| APISIX CI passed | succeeds only when every job above succeeds | none |

`cargo test` runs the unit, integration and doc tests that upstream runs with
`cargo nextest run` and `cargo test --doc`. Upstream advisories are left to the
nightly workflow, run by hand, because they change from day to day.

miri-test skips the `rt_external_io` tests that cannot run under Miri, and
the workflow lists them:

- `udp_socket_round_trip` opens a UDP socket, and
  `a_reset_connection_reports_the_error` sets `SO_LINGER`, which Miri does not
  support.
- `ticks_report_the_next_timer` expects a 50 ms timer to be pending after the
  first tick, and Miri runs too slowly for that.
  `readiness_is_delivered_again_after_would_block` sends 16 MiB each way, which
  takes Miri more than 15 minutes.

These upstream jobs are not mirrored. Add the matching job in the pull request
whose patch changes what it covers:

| Upstream jobs | Why they are not mirrored |
|---|---|
| The Windows and macOS runs of the mirrored jobs; `cross-check`, `cross-check-tier3`, `cross-test-*`, `no-atomic-u64-*`, `wasm32-*`, `freebsd-*`, `check-redox`, `x86_64-fortanix-unknown-sgx` | APISIX runs on Linux x86-64 and arm64 |
| `loom-sync`, `loom-blocking`, `loom-multi-thread` and `loom-util` in `loom.yml` | no patch changes `tokio::sync`, the blocking pool, the multi-thread scheduler or tokio-util yet |
| `loom-compile` | the loom jobs build every loom test |
| The second step of `semver`, which checks the other crates | upstream skips it on `tokio-1.x` branches, and no patch changes another crate |
| `test-workspace-all-features`, `test-workspace-all-features-panic-abort` | they test every crate with `full,test-util`, which the tokio test jobs cover for tokio; add them with a patch that changes another crate |
| `test-integration-tests-per-feature` | it covers the features of `tests-integration` and `tests-build`; add it with a patch that changes them |
| `minimal-versions` | it checks the minimal versions of the dependencies; add it with a patch that adds or changes a dependency |
| `test-parking_lot`, `test-sharded-blocking-queue`, `check-unstable-mt-counters`, `test-unstable-taskdump` | they cover configurations that APISIX does not enable |
| `check-fuzzing`, `check-spelling`, `check-readme` | they check upstream files that this line does not change |

[`apisix-nightly.yml`](../.github/workflows/apisix-nightly.yml) runs only when
started by hand, on any branch: its daily schedule was removed when the line
went on [standby](#status).

- **canary** replays the series onto upstream `master` with
  [`canary.sh`](scripts/canary.sh), then checks the tokio crate with all
  features and tests it with `full,test-util` and the features that the
  patches add, with the newest stable toolchain. It skips backports, and drops later changes to
  files that only those backports added and `master` lacks, such as the
  1.54.x lockfile. A conflict or a failing test means an upstream
  change affects a patch: open an issue and resolve it before the next base
  switch. Patches reported as already upstream can be dropped at that switch.
- **advisories** runs `cargo audit` on the locked dependencies of the line and
  on the upstream release in `apisix/BASE`. It fails on vulnerabilities, on
  unsound and on unmaintained crates, and when the base release is yanked. Like
  upstream on `tokio-1.54.x` (tokio-rs/tokio#8762), it ignores
  RUSTSEC-2026-0441, the unmaintained pin-utils dev dependency. When an
  advisory affects APISIX, switch the base to a fixed release or backport the
  fix, then cut a release.

Check the maintenance tooling itself with `apisix/scripts/tests/run.sh`.

## Testing

Each patch brings the tests that fit what it changes:

1. **Tokio's test suite**, in the existing configurations and in any new
   configuration the patch introduces. A patch that adds a Cargo feature or a
   `cfg` extends the jobs above to cover it.
2. **Concurrency and host tests** for changes to the scheduler, the timer or the
   I/O driver: loom models of the new interleavings, and Rust tests that drive a
   simulated host without NGINX.
3. **NGINX worker scenarios**, run against a release tag before an APISIX build
   adopts it: real sockets, wakeups, timers and worker shutdown. They run in
   the APISIX project that adopts the release, not in this repository.
4. **Client compatibility** for the clients APISIX uses. hyper and Quinn run
   here; the others run with the scenarios of item 3.

## Switching the base

Switch the base when a newer upstream release fixes a problem that affects
APISIX, contains upstream versions of patches, or is due for a planned upgrade.
Prefer the LTS releases listed in the upstream README.

1. Push the commit of the new upstream tag as the branch `apisix/<new version>`.
2. On a topic branch from `dev`, run
   `git rebase -i --autosquash --onto <new tag> <old BASE_COMMIT>`.
   - Drop the patches that the new release contains. `git cherry -v <new tag>
     dev <old BASE_COMMIT>` marks with `-` the patches whose change is in the
     history of the new tag, and the nightly canary reports them. Check the
     tree too: a backport from a release branch can be in that history
     without being in the tree. `master` merged `tokio-1.54.x`, for example,
     but does not keep its lockfile.
   - Update `apisix/BASE` in the commit that adds it.
   - In `apisix-ci.yml`, take the pinned toolchains from upstream `ci.yml` on
     the release branch of the new base (`tokio-<minor>.x`). Keep every
     toolchain pinned: where upstream uses `stable`, pin the newest stable
     release that passes the checks. Review `hyper_tag` and `quinn_tag`, and
     the lists of mirrored and unmirrored jobs in [Checks](#checks).
3. Open a pull request from the topic branch into `apisix/<new version>`. It
   shows the whole series on the new base. Add the output of
   `git range-diff <old BASE_COMMIT>..dev <new tag>..<topic branch>` to the
   description, so that reviewers can see how every patch changed.
4. Once checks pass, merge it. If a shipped APISIX
   release still uses the old line, push the old `dev` tip as
   `apisix/<old version>`. Then a maintainer moves `dev` to the merged line.
   Push the fetched remote branch, not a local one, which may still be at the
   bare upstream tag, and lint it first:

   ```sh
   git fetch origin
   apisix/scripts/check-series.sh --verify-upstream origin/apisix/<new version>
   git push --force-with-lease=dev:<old dev commit> origin \
       refs/remotes/origin/apisix/<new version>:refs/heads/dev
   ```

   Then cut a release.

## Releases

A release is an annotated tag `apisix-<upstream version>-p<N>` on a commit of a
line where `APISIX CI passed` succeeded. `N` starts at 1 for each base. Use the
lint output, which lists every patch and its status, as the tag message:

```sh
apisix/scripts/check-series.sh --verify-upstream <commit> >release-notes.txt
git tag -a apisix-1.54.1-p1 -F release-notes.txt <commit>
git push origin apisix-1.54.1-p1
```

## Repository settings

These settings live outside the repository and need an administrator:

- Default branch: `dev`.
- Branch ruleset for `dev` and `apisix/**`: require a pull request and the
  `APISIX CI passed` check, with no required approval (see
  [Pull requests](#pull-requests)), require linear history, block force
  pushes and deletions, and let only maintainers bypass the rules for a base
  switch.
- Tag rulesets for `apisix-*`: only maintainers create them; nobody updates or
  deletes them. A bypass applies to every rule of a ruleset, so this takes
  two: one restricts creation and lets maintainers bypass it, and the other
  blocks updates and deletions with no bypass.
- Pull requests: allow rebase merging only.
- Runners: the Ubicloud GitHub App has access to this repository, so that the
  `ubicloud-standard-4` jobs of `apisix-ci.yml` get runners.
- Actions: enable workflows in this fork, and disable the upstream workflows
  that the APISIX workflows replace:
  - `CI` and `Loom` only run on `master` and `tokio-*.x`. `apisix-ci.yml`
    mirrors the jobs that the line needs.
  - `Stress Test` runs on every pull request; the stress test job of
    `apisix-ci.yml` runs the same check.
  - `Security Audit` runs `cargo deny check` every day from the default
    branch, and `Pull Request Security Audit` runs it when a manifest changes.
    The cargo deny job checks the same licenses, bans and sources policy on
    every pull request, and the nightly advisories job, run by hand, checks
    advisories with the same ignore list, failing on unsound and unmaintained
    crates as cargo-deny does.
  - `Pull Request Labeler` only does anything in tokio-rs/tokio.
