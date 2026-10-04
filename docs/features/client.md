# client — cargo shim, backend selection, rbs CLI

## Scope
The user/agent-facing binary (`crates/rbs-client`, binary name `rbs`). Invoked
as `cargo` (shim) or `rbs` (CLI). Non-scope: scheduling (server), config schema
(config), rsync/kache invocation details (sync).

## Entry points
- `cargo <args>` via shim: `~/.local/share/rbs/shim/cargo` (hardlink to `rbs`), directory prepended to PATH in agent environments. `argv[0]` file name == `cargo` → shim mode with the remaining args.
- `rbs status` — probe each backend (remote via ssh, local via socket) and print one line each with RTT / tokens / mem / load / queued / running, or the failure reason. Exit 0 if any backend answered.
- `rbs exec [--mode auto|remote|local|plain] -- <cmd…>` — run an arbitrary command through the chain (cargo policy — `local_subcommands`, post-build — is *not* applied).
- `rbs server [--socket P] [--tokens N]` → `rbs_server::run_server(cfg, ServerOpts)`.
- `rbs proxy [--socket P]` → `rbs_server::run_proxy(socket)` (default `cfg.local_server.socket`).
- `rbs setup [--role client|server] [--remote-host H] [--force]` → `rbs_setup::setup` with `self_exe = current_exe()` (`laptop`/`node0` still parse as `client`/`server`).
- `rbs bootstrap [--server H] [--clients a,b] [--dry-run] [--force]` → `rbs_setup::bootstrap` with `workspace = cwd`; prints the per-host table from `rbs_setup::render_report`, exit 1 if `!report.ok()`.
- `rbs doctor [--remote]` → `rbs_setup::doctor`, prints `ok  /FAIL name detail` rows, exit 1 if `!report.ok()`.

Logging: `tracing-subscriber` to stderr, filter from `RBS_LOG` (default `warn`),
every line prefixed `rbs: ` (custom `MakeWriter`) so agent transcripts show why
a build ran where it did.

## Subcommand detection (`cargo_args::CargoArgs`)
Cargo's grammar is `cargo [+toolchain] [global options…] <subcommand> [args]`.
`CargoArgs::parse(argv)` (pure; `None` when `argv[0]`'s file name is not
`cargo`, so `rbs exec -- make -C dir` is never reinterpreted) walks it:
1. `argv[1]` with a `+` prefix is the toolchain override (rustup only looks
   at that one position; `toolchain_override_token`).
2. Every following token that is a recognised global option is skipped:
   - with a separate or attached value: `-Z <x>`/`-Z<x>`, `-C <dir>`/`-C<dir>`/`-C=<dir>`,
     `--config <kv>`/`--config=<kv>`, `--color <c>`/`--color=<c>`;
   - flags: `--locked`, `--offline`, `--frozen`, `-v`/`-vv`/`-vvv…`,
     `--verbose`, `-q`, `--quiet`.
3. The first token that is not one of those is the **head**:
   - `Head::Info(flag)`: `-V`, `--version`, `-vV`, `--list`, `-h`, `--help`,
     `--explain`/`--explain=<code>`;
   - `Head::Unrecognized(flag)`: any other `-…` token; never guessed past;
   - `Head::Missing`: argv ran out (bare `cargo`, `cargo -C dir`, or an
     option whose value is missing);
   - `Head::Subcommand(name)`: anything else.

Every subcommand-dependent decision in `run()` (passthrough, the
`local_subcommands` bypass, `COMPILING_SUBCOMMANDS`/`wants_touch`, the
post-build `== Some("build")` gate) goes through `ShimInput::subcommand()` /
`ShimInput::passthrough()`, which read the parse. The parse borrows the argv,
so it can never go stale.

`-C <dir>` handling:
- **Effective cwd.** `cargo_args::effective_cwd(process_cwd, argv)` =
  `process_cwd.join(dir)` (absolute `dir` replaces it), canonicalised like
  `current_dir()` is (lexical join if it does not exist, so the real cargo
  reports the error). `main.rs::run_chain` computes it *before* loading the
  config and passes it to `ShimInput::from_env` as `cwd`. So config
  discovery (`.rbs.toml`), pin detection (`pinned`), the toolchain
  fingerprint, `workspace_root` (the rsync source and the kache pull root),
  `JobRequest.cwd` (the remote/local job's cwd) and the store-touch
  workspace all use the `-C` directory.
- **Forwarding.** Jobs get `ShimInput::job_argv()` = argv with every
  pre-subcommand `-C` token (and its separate value) removed; everything else
  (`+toolchain`, `-Zunstable-options`, `--config`, `--locked`, `-v`, …) is
  forwarded in place. `-Zunstable-options` stays: it is still accepted
  without `-C` on nightly (and `-C` itself needs nightly). A `-C` after the
  subcommand belongs to the subcommand and is kept.
- **Local exec** (passthrough, `local_subcommands`, plain mode/backend,
  fingerprint fallback, post-build relink) always gets the original argv,
  `-C` included: the process cwd is unchanged, so the real cargo resolves
  `-C` exactly as the user wrote it.

**Before this** (fixed on `fix/shim-global-flags`), `subcommand()` took
`argv[1]` (or `argv[2]` after `+toolchain`) and `is_passthrough` treated any
token starting with `-` as "run the real cargo locally". So every invocation
with a leading global option — notably agents' `cargo -Zunstable-options -C
/path/to/worktree test -p foo` — silently ran on the laptop, logged only at
debug, and never reached the remote. (The `+toolchain` PR before it fixed the
same class of bug for `+toolchain` only.)

## Shim control flow (`shim::run`)
```
0. if RBS_SHIM_ACTIVE=1 in env → exec real cargo immediately (recursion guard; main.rs)
1. cwd = cargo_args::effective_cwd(current_dir, argv) (the `-C` dir, if any);
   cfg = rbs_config::load(cwd); input = ShimInput::from_env (cwd, argv=["cargo",…],
   env = filter_env(allowlist), identity = hostname/pid/RBS_LABEL, tty = stdout isatty,
   toolchain_override = the "+<name>" token at argv[1], if any)
2. mode == plain → exec real cargo
   passthrough (cargo policy only; `ShimInput::passthrough()` →
   `PassthroughReason`): no subcommand after the global options, an info flag
   (`-V`, `--version`, `--list`, `-h`, `--help`, `--explain`), an unrecognised
   global flag, or a subcommand ∈ PASSTHROUGH_SUBCOMMANDS (metadata,
   locate-project, fmt, add, update, clean, install, …) → `info!(reason, argv)`
   and exec real cargo (full original argv). Structural guard: `cargo -V`/`cargo
   metadata` from any tool (including rbs's own fingerprinting) can never
   become a job.
   subcommand() ∈ policy.local_subcommands (cargo policy only) →
   `info!(reason="local_subcommands", …)` and exec real cargo
3. fp = rbs_toolchain::fingerprint(cwd, input.toolchain_override.as_deref())
   (auto: failure → warn + plain; forced: exit 1). An explicit override makes
   `rustc`/`cargo` get invoked as `rustc +<name> -vV` / `cargo +<name> -V`
   instead of the directory default — see `docs/features/toolchain.md`.
4. if mode ∈ {auto, remote} && remote.enabled:
     conn = SshTransport.connect() ; probe(conn) = Hello + Status, both under
     connect_timeout_ms; RTT = the Status round trip (Hello pays the ssh
     session handshake, ~200 ms even on a LAN, and must not count). The handshaken conn is kept for Submit.
5. decision = backend::select(mode, probe, local configured, cfg)   # pure table
   every skipped backend is logged at warn with its reason; empty chain → exit 1
6. for backend in decision.chain:
     remote: root = rbs_sync::workspace_root(cwd); rbs_sync::push(root, host)
             (either failing → warn, next backend); submit on the kept conn.
             JobRequest carries both `toolchain` (the fingerprint from step 3)
             and `toolchain_override` (the raw "+<name>", if any) so the
             server fingerprints the same override on its own mirrored cwd
             (`Runner::check_toolchain`) before comparing.
     local:  LocalTransport.connect() (autostart: spawn `<current_exe> server --socket P`
             via self_spawn::command (argv[0] overridden to "rbs" so this
             lands in cli_main even if <current_exe> is the cargo shim path)
             detached — own process group, stdio null — and retry ≤3 s); Hello; submit
     plain:  exec real cargo; return
   submit streams JobEvents: Stdout→stdout, Stderr→stderr, Queued → info
   "queued (position N)". SIGINT/SIGTERM → send Cancel{id}, keep draining to Exited.
     Exited(status)            → go to 7
     Rejected::ToolchainMismatch → ShimInput::hard_mismatch() (pinned workspace OR an
                                    explicit `+toolchain` override on this invocation):
                                    print rbs_toolchain::Mismatch, exit 1, NO fallback;
                                    neither: loud warning + next backend
     Rejected::Saturated / other / transport error → warn, next backend
7. if backend == remote && cargo policy && subcommand() == "build" && status.success()
      && post_build == pull_and_link:
     spawn store-touch (see 9); rbs_sync::pull(root) (failure → warn, continue);
     exec real `cargo build <same args>` (the full argv, override included, so
     the local relink still uses the same toolchain the remote build used)
8. exit with ExitStatus::as_process_exit_code() (Code(n) → n, Signal(s) → 128+s)
9. store-touch trigger: when cargo policy applies, `cfg.store.touch` is true and
   subcommand() ∈ COMPILING_SUBCOMMANDS (build, test, check, clippy, doc, bench, run),
   fire-and-forget `hooks.spawn_touch(dir)` → detached
   `<current_exe> store-touch --workspace <dir>` via self_spawn::command
   (argv[0] overridden to "rbs", same reason as the local autostart above;
   own process group, stdio null; spawn failure = debug log). Server-backed
   jobs fire it after a
   successful exit (dir = cwd; the remote pull-and-link path fires with the
   already-resolved root). Every locally *exec'd* cargo replaces the process,
   so those paths fire it BEFORE the exec (the detached child outlives it):
   mode=plain, local_subcommands bypass, fingerprint-failure fallback, and the
   plain backend in the chain. Consequence: for exec'd plain builds the touch
   fires regardless of the build's eventual exit code. Never fired for
   passthrough subcommands, failed server-backed jobs, `rbs exec`
   (cargo_policy=false), or `store.touch = false`.
```
The job env always contains `RBS_SHIM_ACTIVE=1`; exec'd real cargo gets
`RUSTC_WRAPPER=kache` (unless already set) and `RBS_SHIM_ACTIVE=1`.

Real cargo resolution (`real_cargo::resolve`): `$CARGO_HOME/bin/cargo`, then
`$HOME/.cargo/bin/cargo` (rustup proxies, so `rust-toolchain.toml` is honoured),
then the first `cargo` on PATH — always skipping any candidate whose directory
is the running executable's directory (the shim dir). Exec replaces the process
(`CommandExt::exec`).

## Backend decision table (`backend::select`, pure)
| mode   | remote ok | local | chain                  |
|--------|-----------|-------|------------------------|
| auto   | yes       | any   | remote, (local), plain |
| auto   | no        | yes   | local, plain           |
| auto   | no        | no    | plain                  |
| remote | yes       | any   | remote                 |
| remote | no        | any   | none → error           |
| local  | any       | yes   | local                  |
| local  | any       | no    | none → error           |
| plain  | any       | any   | plain                  |

"remote ok" = `remote.enabled` ∧ probe succeeded ∧ `rtt <= max_rtt_ms` ∧
`capacity.accepting`. "local" = `local_server.enabled` (socket reachability is
discovered later in the chain; failure there falls through like any other).
`Decision { chain, skipped: Vec<Skip { backend, reason: SkipReason }> }`.

## Files
- `crates/rbs-client/src/main.rs` — argv[0] dispatch (`invoked_as_cargo`), clap CLI (incl. `rbs store-touch`), logging init, `RealHooks` (production `shim::Hooks`; `spawn_touch` uses `self_spawn::command`), signal future (SIGINT/SIGTERM).
- `crates/rbs-client/src/cargo_args.rs` — cargo command-line grammar: `CargoArgs::parse(argv) -> Option<CargoArgs>` (`toolchain`, `chdir`, `head`, `subcommand()`, `job_argv()`, `workdir(process_cwd)`), `Head`, `effective_cwd(process_cwd, argv)`, `toolchain_override_token(argv)`, `PassthroughReason` (Display), `passthrough_reason(head, table)`.
- `crates/rbs-client/src/shim.rs` — `ShimInput` (`cwd` = effective cwd, incl. `toolchain_override`, `cargo_args()`, `subcommand()`, `passthrough()`, `job_argv()`, `hard_mismatch()`), `PASSTHROUGH_SUBCOMMANDS`, `Hooks` trait (remote/local transports, `fingerprint(cwd, toolchain)`, workspace_root, push, pull, exec_local, spawn_touch, stdout, stderr, cancel_signal), `run(input, &hooks) -> i32`, `submit` (event pump + cancel forwarding), `COMPILING_SUBCOMMANDS`.
- `crates/rbs-client/src/backend.rs` — `Backend`, `RemoteProbe`, `SkipReason`, `Decision`, `select()`.
- `crates/rbs-client/src/transport.rs` — `Transport` / `Conn` traits (boxed futures, object-safe), `Framed<R,W>` newline-JSON duplex, `UnixTransport`, `SshTransport` (`ssh -o BatchMode=yes -o ConnectTimeout=<ceil secs> <host> rbs proxy`, child kept alive by the conn, killed on drop), `FakeTransport` (test-only: scripted replies, records sends, counts connects), `probe()`, `hello()`, `probe_with_timeout()`.
- `crates/rbs-client/src/local.rs` — `LocalTransport` (unix socket + autostart/retry; autostart spawn uses `self_spawn::command`).
- `crates/rbs-client/src/self_spawn.rs` — `command(program) -> Command`, `SAFE_ARGV0`: builds a detached self-spawn with argv[0] explicitly overridden (`CommandExt::arg0`) so the child's own `invoked_as_cargo()` is always `false`, regardless of what `program`'s file name is. Shared by `main.rs::RealHooks::spawn_touch` and `local.rs::LocalTransport::spawn_server` — both exec `self.exe`, which IS the `cargo` shim hardlink/symlink's path when the current process was itself invoked as `cargo`.
- `crates/rbs-client/src/real_cargo.rs` — `resolve`, `find`, `command`, `exec`, `shim_active`, `SHIM_ACTIVE_ENV`.
- `crates/rbs-client/src/status.rs` — `rbs status` probing and line formatting.

(The planned `stream.rs` was folded into `shim::submit`; it is small and needs the hooks.)

## Tests (hermetic, `cargo test -p rbs`)
- `backend`: every row of the table, RTT boundary (== max ok, +1 skipped), disabled flags.
- `transport`: framing round trip over `tokio::io::duplex` (Hello/Status/Submit/Events incl. non-UTF-8 bytes), version mismatch, closed/unexpected, truncated frame at EOF, ssh argv.
- `shim` against `FakeTransport`: streaming to the right fds + exit code (incl. signal → 128+n), ToolchainMismatch → exit 1 with no local connect and no exec, Saturated → local, `local_subcommands` bypass, plain mode, pull-and-link after a successful remote build only, push failure → local, probe failure → local → plain, forced remote errors without fallback, not-accepting remote is never pushed to, `rbs exec` ignores cargo policy;
  store-touch trigger matrix: fired on success for compiling subcommands on
  remote/local/plain (pre-exec ordering asserted on exec'd paths), not on
  failed jobs, not for passthrough, not for `rbs exec`, not when
  `store.touch = false`.
  `+toolchain` override matrix: `toolchain_override_token` only recognizes
  `argv[1]`; `+toolchain install`/`+toolchain run` resolve exactly like
  plain `install`/`run` (passthrough-local / local_subcommands bypass,
  override forwarded verbatim in the exec'd argv); `+toolchain build` pulls
  and links identically to plain `build` and fingerprints with the override
  (asserted via the `fingerprinted_with` test hook); a mismatch under
  `+toolchain` is a hard error even with `pinned = false`; `+toolchain -v
  build` and plain `-v build` go to the backend chain like plain `build`.
  Global-option matrix: `-Zunstable-options -C /wt test -p foo` reaches the
  remote with cwd `/wt` (workspace root, push, fingerprint and touch all in
  `/wt`) and argv `cargo -Zunstable-options test -p foo`; a `-C` `build`
  pulls in `/wt` and relinks with the original argv; `--config`/`--locked`/
  `-vv`/`--color` are forwarded verbatim; `-C dir` with no subcommand, `-C
  dir --version`, `--list`, `--explain`, `-C dir metadata` stay local with
  the full argv; `rbs exec -- make -C …` is untouched.
- `cargo_args`: table-driven head detection (plain, `-Z`/`-C`/`--config`/
  `--color` in separate/attached/`=` forms, `+toolchain`, verbose/quiet,
  info flags, missing subcommand, unrecognised flags), `subcommand()`,
  non-cargo argv is not parsed, `job_argv()` drops only pre-subcommand `-C`,
  `workdir()` (absolute/relative), `effective_cwd()` canonicalisation and
  missing-dir fallback, `passthrough_reason`.
- `real_cargo`: PATH walk skips the shim dir, CARGO_HOME / ~/.cargo preference, non-executables ignored, env of the exec'd command.
- `local`: fails fast without autostart, spawn failure reported, autostart connects once the (fake, python3) server listens.
- `self_spawn`: the built `Command`'s argv[0] is the override (not the program's file name), verified by actually spawning `/bin/sh -c 'printf %s "$0"'` and reading `$0` back — including the exact bug scenario where `program`'s path is a symlink literally named `cargo`.
- `status`: line formatting for ok / unavailable.

## Invariants
- The shim never recurses: `RBS_SHIM_ACTIVE=1` is set on jobs, on exec'd cargo, and on every subprocess `rbs_toolchain::fingerprint` spawns; if present at startup the shim execs real cargo before loading config. (Without the fingerprint guard the shim fork-bombed via `cargo -V` — found in integration, now covered by tests in rbs-toolchain and the passthrough table.)
- The remote `rbs` is invoked by explicit path (`[remote] remote_bin`, default `.local/bin/rbs`) because non-interactive ssh shells lack `~/.local/bin` on PATH.
- Exit code of the agent's `cargo` == exit code of the job (or 1 for rbs errors; rbs errors go to stderr prefixed `rbs:`).
- Interactive signals are forwarded as `Cancel`; the ssh child is killed when the connection is dropped.
- Toolchain mismatch is contract-aware: if the workspace has a `rust-toolchain.toml`/`rust-toolchain` file (`ShimInput.pinned`, via `rbs_toolchain::find_toolchain_file`) **or** this invocation named an explicit `cargo +<toolchain> …` override (`ShimInput.toolchain_override`) — `ShimInput::hard_mismatch()` ORs the two — mismatch is a hard error with no fallback; with neither, the workspace gets a loud stderr warning ("pin the workspace to build remotely") and falls through to the next backend. The two sources are kept as separate fields rather than one merged into the other: `pinned` answers "does this workspace have a pin file" and `toolchain_override` answers "did this specific invocation name a toolchain", and only `hard_mismatch()` combines them.
- A `+toolchain` override, when present, can only appear at `argv[1]` (cargo's own grammar). `CargoArgs::parse` skips it and every recognised global option to find the head; it is the single source every subcommand-dependent decision in `run()` reads from — see "Subcommand detection" above. Unrecognised leading flags are never guessed past: they run the real cargo locally.
- `ShimInput.cwd` is always the effective cwd (`-C` applied). Jobs never carry `-C` (their cwd *is* that dir); locally exec'd cargo always gets the original argv.
- Passthrough and `local_subcommands` decisions are logged at `info` with a `reason` field (visible with `RBS_LOG=info`; the default filter is `warn`).
- All fallbacks are logged at `warn` with the reason.
- `rbs status` and the shim never contact the remote when `remote.enabled = false` or mode ∈ {local, plain}.
- `invoked_as_cargo()` dispatch is purely on argv[0]'s file name. Every detached self-spawn of `self.exe` (store-touch after a build, local-server autostart) goes through `self_spawn::command`, which overrides argv[0] to `"rbs"` via `CommandExt::arg0`. Without this, when the running process was itself invoked as `cargo` through the shim hardlink/symlink, `self.exe`'s file name IS `cargo`, so the child's own `invoked_as_cargo()` would return `true` and it would re-enter the shim: `store-touch` got submitted as a remote/local *job* (`argv=["cargo","store-touch",…]`, failing with "could not find Cargo.toml") instead of running `Cmd::StoreTouch`, and the autostart child fell through toolchain fingerprinting instead of starting `rbs server`.
- **Known limitation (unrelated to `+toolchain` overrides):** the post-build pull-and-link step (`rbs_sync::pull` + local `cargo build`) relies on kache's cache keys matching between the remote build and the local relink, which in turn relies on `CARGO_TARGET_DIR` (if set) being the *same absolute path string* on both hosts — true by construction for the default `target/` inside the (mirrored-path) workspace root, and still true for an explicit `CARGO_TARGET_DIR` as long as it resolves to the identical absolute path on both machines (e.g. an absolute path under the mirrored `$HOME`). `rbs-sync`'s rsync push only ever excludes a literal `target/`; a custom `CARGO_TARGET_DIR` directory name is not specially excluded or included. This was not changed by the `+toolchain` fix and was not reproducible as a distinct bug in testing — see `docs/features/sync.md`'s Invariants for the underlying assumption.
