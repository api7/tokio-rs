# Tokio for Apache APISIX

This is API7's maintenance repository for the Tokio changes that Apache APISIX
needs on top of released Tokio versions. Use upstream
[tokio-rs/tokio](https://github.com/tokio-rs/tokio) for anything else.

- The line is on standby: api7/apisix-v4-lab now uses upstream
  tokio-rs/tokio#8479 as its default Tokio host (api7/apisix-v4-lab#75),
  `apisix-1.54.1-p3` stays as the fallback, and the nightly checks only run
  by hand. The external I/O
  patches are archived once a Tokio release ships tokio-rs/tokio#8479. See
  [Status](../apisix/README.md#status).
- `dev` holds the current line: the upstream release named in
  [`apisix/BASE`](../apisix/BASE) and a linear series of reviewed patches.
- Builds use release tags `apisix-<version>-p<N>`, never a branch.
- The changes to the Tokio crates are general capabilities, not APISIX code.
  They are proposed to tokio-rs/tokio from `upstream/<topic>` branches that
  carry only those changes, and dropped here once a release contains them.

How the line is maintained, how to contribute and how to use a release:
[`apisix/README.md`](../apisix/README.md).

The upstream Tokio README: [`README.md`](../README.md).
