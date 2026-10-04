//! Cargo's command-line grammar as far as the shim needs it:
//! `cargo [+toolchain] [global options…] <subcommand> [args…]`.
//!
//! The shim must find the real subcommand behind cargo's leading global
//! options (`-Zunstable-options -C /wt test …` is a `test`, not a flag), use a
//! `-C <dir>` as the job's working directory, and forward everything else
//! unchanged. See docs/features/client.md, "Subcommand detection".

use std::fmt;
use std::path::{Path, PathBuf};

/// What sits at the subcommand position once the `+toolchain` override and
/// every recognised global option have been skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Head<'a> {
    /// A real subcommand (`build`, `test`, `metadata`, an external `foo`, …).
    Subcommand(&'a str),
    /// A pure-info flag that makes cargo print something and exit
    /// (`-V`, `--version`, `--list`, `-h`, `--help`, `--explain`).
    Info(&'a str),
    /// A flag the shim does not know how to skip. It is never guessed past.
    Unrecognized(&'a str),
    /// Nothing after the global options (bare `cargo`, `cargo -C dir`, or an
    /// option whose value is missing).
    Missing,
}

/// A parsed cargo invocation. Borrows the argv it was parsed from, so the
/// parse can never go stale relative to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CargoArgs<'a> {
    argv: &'a [String],
    /// `+<name>` at `argv[1]`, without the `+`.
    pub toolchain: Option<&'a str>,
    /// The `-C <dir>` value, if any (the last one when repeated), verbatim.
    pub chdir: Option<&'a str>,
    /// argv indices of every `-C` token and its separate value token.
    chdir_tokens: Vec<usize>,
    pub head: Head<'a>,
}

/// How one leading token is consumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    /// A global option with no value (`--locked`, `-vv`, `-q`, …).
    Flag,
    /// A global option whose value is the *next* token (`-C dir`).
    TakesValue(Opt),
    /// A global option with its value attached (`-Cdir`, `--config=k=v`).
    Attached(Opt, &'a str),
    Info,
    Unrecognized,
    Positional,
}

/// Global options that carry a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opt {
    Chdir,
    Unstable,
    Config,
    Color,
}

fn classify(tok: &str) -> Token<'_> {
    const FLAGS: &[&str] = &[
        "--locked",
        "--offline",
        "--frozen",
        "--verbose",
        "--quiet",
        "-q",
    ];
    const INFO: &[&str] = &["-V", "--version", "--list", "-h", "--help", "--explain"];
    if !tok.starts_with('-') || tok == "-" {
        return Token::Positional;
    }
    if FLAGS.contains(&tok) || is_verbose_cluster(tok) {
        return Token::Flag;
    }
    if INFO.contains(&tok) || tok.starts_with("--explain=") || is_version_cluster(tok) {
        return Token::Info;
    }
    for (name, opt) in [("--config", Opt::Config), ("--color", Opt::Color)] {
        if tok == name {
            return Token::TakesValue(opt);
        }
        if let Some(v) = tok.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
            return Token::Attached(opt, v);
        }
    }
    for (name, opt) in [("-C", Opt::Chdir), ("-Z", Opt::Unstable)] {
        if tok == name {
            return Token::TakesValue(opt);
        }
        if let Some(rest) = tok.strip_prefix(name) {
            // clap accepts both `-Cdir` and `-C=dir`.
            return Token::Attached(opt, rest.strip_prefix('=').unwrap_or(rest));
        }
    }
    Token::Unrecognized
}

/// `-v`, `-vv`, `-vvv`, …
fn is_verbose_cluster(tok: &str) -> bool {
    tok.strip_prefix('-')
        .is_some_and(|r| !r.is_empty() && r.chars().all(|c| c == 'v'))
}

/// `-vV`, `-Vv`, … (verbose version): info, like `-V`.
fn is_version_cluster(tok: &str) -> bool {
    tok.strip_prefix('-').is_some_and(|r| {
        !r.is_empty() && r.contains('V') && r.chars().all(|c| c == 'v' || c == 'V')
    })
}

/// `+<name>` at `argv[1]` (with at least one character after the `+`), the
/// only position the rustup proxy recognises a toolchain override in.
pub fn toolchain_override_token(argv: &[String]) -> Option<&str> {
    argv.get(1)
        .and_then(|s| s.strip_prefix('+'))
        .filter(|s| !s.is_empty())
}

/// Whether `argv[0]` names cargo (`cargo` or any path ending in `/cargo`).
fn is_cargo(argv: &[String]) -> bool {
    argv.first()
        .and_then(|p| Path::new(p).file_name())
        .is_some_and(|f| f == "cargo")
}

impl<'a> CargoArgs<'a> {
    /// Parse a full argv (`argv[0]` included). `None` when `argv[0]` is not
    /// cargo (`rbs exec -- make -C dir` must not be reinterpreted).
    pub fn parse(argv: &'a [String]) -> Option<Self> {
        if !is_cargo(argv) {
            return None;
        }
        let toolchain = toolchain_override_token(argv);
        let mut i = if toolchain.is_some() { 2 } else { 1 };
        let mut chdir = None;
        let mut chdir_tokens = Vec::new();
        let head = loop {
            let Some(tok) = argv.get(i) else {
                break Head::Missing;
            };
            match classify(tok) {
                Token::Flag => i += 1,
                Token::TakesValue(opt) => {
                    let Some(value) = argv.get(i + 1) else {
                        // Let the real cargo report the missing value.
                        break Head::Missing;
                    };
                    if opt == Opt::Chdir {
                        chdir = Some(value.as_str());
                        chdir_tokens.extend([i, i + 1]);
                    }
                    i += 2;
                }
                Token::Attached(opt, value) => {
                    if opt == Opt::Chdir {
                        chdir = Some(value);
                        chdir_tokens.push(i);
                    }
                    i += 1;
                }
                Token::Info => break Head::Info(tok),
                Token::Unrecognized => break Head::Unrecognized(tok),
                Token::Positional => break Head::Subcommand(tok),
            }
        };
        Some(Self {
            argv,
            toolchain,
            chdir,
            chdir_tokens,
            head,
        })
    }

    /// The real subcommand, if the head is one.
    pub fn subcommand(&self) -> Option<&'a str> {
        match self.head {
            Head::Subcommand(s) => Some(s),
            Head::Info(_) | Head::Unrecognized(_) | Head::Missing => None,
        }
    }

    /// The argv a server-side cargo runs: identical to the original except
    /// that every `-C` (and its value) is removed, because the job's working
    /// directory already *is* that directory. `-Zunstable-options` and all
    /// other global options are kept in place: they are still meaningful (or
    /// harmless) without `-C`.
    pub fn job_argv(&self) -> Vec<String> {
        self.argv
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.chdir_tokens.contains(i))
            .map(|(_, a)| a.clone())
            .collect()
    }

    /// The directory cargo would act in: `process_cwd` with `-C` applied
    /// (relative `-C` resolves against `process_cwd`). Purely lexical.
    pub fn workdir(&self, process_cwd: &Path) -> PathBuf {
        match self.chdir {
            Some(dir) => process_cwd.join(dir),
            None => process_cwd.to_path_buf(),
        }
    }
}

/// The shim's effective working directory for `argv` run from `process_cwd`:
/// the `-C` directory when cargo is given one (canonicalised like
/// `current_dir()` is, falling back to the lexical join when it does not
/// exist so the real cargo reports the error), else `process_cwd`.
pub fn effective_cwd(process_cwd: &Path, argv: &[String]) -> PathBuf {
    match CargoArgs::parse(argv) {
        Some(args) if args.chdir.is_some() => {
            let dir = args.workdir(process_cwd);
            match dir.canonicalize() {
                Ok(c) => c,
                Err(e) => {
                    tracing::debug!(dir = %dir.display(), error = %e, "cannot canonicalize -C directory");
                    dir
                }
            }
        }
        _ => process_cwd.to_path_buf(),
    }
}

/// Why an invocation runs the real cargo locally instead of becoming a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassthroughReason<'a> {
    NoSubcommand,
    InfoFlag(&'a str),
    UnrecognizedFlag(&'a str),
    NonBuildSubcommand(&'a str),
}

impl fmt::Display for PassthroughReason<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSubcommand => f.write_str("no subcommand"),
            Self::InfoFlag(flag) => write!(f, "info flag {flag}"),
            Self::UnrecognizedFlag(flag) => write!(f, "unrecognized global flag {flag}"),
            Self::NonBuildSubcommand(s) => write!(f, "non-build subcommand {s}"),
        }
    }
}

/// `None` when the invocation should go through the backend chain.
/// `non_build` is the passthrough subcommand table.
pub fn passthrough_reason<'a>(head: Head<'a>, non_build: &[&str]) -> Option<PassthroughReason<'a>> {
    match head {
        Head::Missing => Some(PassthroughReason::NoSubcommand),
        Head::Info(f) => Some(PassthroughReason::InfoFlag(f)),
        Head::Unrecognized(f) => Some(PassthroughReason::UnrecognizedFlag(f)),
        Head::Subcommand(s) if non_build.contains(&s) => {
            Some(PassthroughReason::NonBuildSubcommand(s))
        }
        Head::Subcommand(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(args: &[&str]) -> Vec<String> {
        std::iter::once("cargo")
            .chain(args.iter().copied())
            .map(String::from)
            .collect()
    }

    #[test]
    fn head_detection_table() {
        use Head::*;
        let cases: &[(&[&str], Head<'static>)] = &[
            (&["build"], Subcommand("build")),
            (&["test", "-p", "x"], Subcommand("test")),
            (&["check", "--", "-C"], Subcommand("check")),
            (
                &["-Zunstable-options", "-C", "/wt", "test", "-p", "x"],
                Subcommand("test"),
            ),
            (
                &["-Z", "unstable-options", "-C", "/wt", "test"],
                Subcommand("test"),
            ),
            (
                &["-Zunstable-options", "-C/wt", "build"],
                Subcommand("build"),
            ),
            (
                &["-Zunstable-options", "-C=/wt", "build"],
                Subcommand("build"),
            ),
            (&["--config", "k=v", "check"], Subcommand("check")),
            (&["--config=build.jobs=4", "check"], Subcommand("check")),
            (&["+nightly", "build"], Subcommand("build")),
            (
                &["+nightly", "-Zunstable-options", "-C", "d", "clippy"],
                Subcommand("clippy"),
            ),
            (
                &["--locked", "--offline", "--frozen", "build"],
                Subcommand("build"),
            ),
            (&["-v", "build"], Subcommand("build")),
            (&["-vv", "--verbose", "build"], Subcommand("build")),
            (&["-q", "--quiet", "test"], Subcommand("test")),
            (&["--color", "never", "build"], Subcommand("build")),
            (&["--color=always", "build"], Subcommand("build")),
            (&["+stable", "-v", "build"], Subcommand("build")),
            (
                &["metadata", "--format-version", "1"],
                Subcommand("metadata"),
            ),
            (&["-V"], Info("-V")),
            (&["--version"], Info("--version")),
            (&["-vV"], Info("-vV")),
            (&["--list"], Info("--list")),
            (&["-h"], Info("-h")),
            (&["--help"], Info("--help")),
            (&["--explain", "E0308"], Info("--explain")),
            (&["--explain=E0308"], Info("--explain=E0308")),
            (&["+nightly", "-V"], Info("-V")),
            (&["-C", "/wt", "--version"], Info("--version")),
            (&[], Missing),
            (&["+nightly"], Missing),
            (&["-C", "/wt"], Missing),
            (&["-Zunstable-options", "-C", "/wt"], Missing),
            (&["-C"], Missing),
            (&["--config"], Missing),
            (&["--bogus", "build"], Unrecognized("--bogus")),
            (&["-x", "build"], Unrecognized("-x")),
        ];
        for (args, want) in cases {
            let a = argv(args);
            let got = CargoArgs::parse(&a).expect("argv[0] is cargo");
            assert_eq!(got.head, *want, "{args:?}");
        }
    }

    #[test]
    fn subcommand_only_for_real_subcommands() {
        let a = argv(&["-Zunstable-options", "-C", "/wt", "test", "-p", "x"]);
        assert_eq!(
            CargoArgs::parse(&a).and_then(|c| c.subcommand()),
            Some("test")
        );
        for args in [&["-V"][..], &["--list"], &[], &["-C", "/wt"], &["--bogus"]] {
            let a = argv(args);
            assert_eq!(
                CargoArgs::parse(&a).and_then(|c| c.subcommand()),
                None,
                "{args:?}"
            );
        }
    }

    #[test]
    fn toolchain_and_chdir_are_extracted() {
        let a = argv(&["+nightly", "-Zunstable-options", "-C", "/wt", "test"]);
        let c = CargoArgs::parse(&a).expect("cargo");
        assert_eq!(c.toolchain, Some("nightly"));
        assert_eq!(c.chdir, Some("/wt"));

        let a = argv(&["-C/wt", "build"]);
        assert_eq!(CargoArgs::parse(&a).and_then(|c| c.chdir), Some("/wt"));
        let a = argv(&["-C=/wt", "build"]);
        assert_eq!(CargoArgs::parse(&a).and_then(|c| c.chdir), Some("/wt"));
        let a = argv(&["build", "-C", "/not-global"]);
        assert_eq!(
            CargoArgs::parse(&a).and_then(|c| c.chdir),
            None,
            "-C after the subcommand is the subcommand's business"
        );
    }

    #[test]
    fn non_cargo_argv_is_not_parsed() {
        let a: Vec<String> = ["make", "-C", "dir", "all"].map(String::from).to_vec();
        assert!(CargoArgs::parse(&a).is_none());
        let a: Vec<String> = ["/usr/bin/cargo", "build"].map(String::from).to_vec();
        assert_eq!(
            CargoArgs::parse(&a).and_then(|c| c.subcommand()),
            Some("build")
        );
    }

    #[test]
    fn job_argv_drops_only_chdir() {
        let cases: &[(&[&str], &[&str])] = &[
            (
                &["-Zunstable-options", "-C", "/wt", "test", "-p", "foo"],
                &["-Zunstable-options", "test", "-p", "foo"],
            ),
            (
                &[
                    "+nightly",
                    "-Z",
                    "unstable-options",
                    "-C/wt",
                    "--locked",
                    "build",
                ],
                &["+nightly", "-Z", "unstable-options", "--locked", "build"],
            ),
            (
                &["-C=/wt", "-Zunstable-options", "--config", "k=v", "check"],
                &["-Zunstable-options", "--config", "k=v", "check"],
            ),
            (
                &["--color", "never", "-vv", "build", "--release"],
                &["--color", "never", "-vv", "build", "--release"],
            ),
            (
                // A `-C` after the subcommand belongs to it and is kept.
                &[
                    "-Zunstable-options",
                    "-C",
                    "/wt",
                    "rustc",
                    "--",
                    "-C",
                    "opt-level=3",
                ],
                &["-Zunstable-options", "rustc", "--", "-C", "opt-level=3"],
            ),
        ];
        for (args, want) in cases {
            let a = argv(args);
            let c = CargoArgs::parse(&a).expect("cargo");
            assert_eq!(c.job_argv(), argv(want), "{args:?}");
        }
    }

    #[test]
    fn workdir_is_the_chdir_dir() {
        let cwd = Path::new("/home/u/main");
        let a = argv(&["-Zunstable-options", "-C", "/home/u/wt", "test"]);
        let c = CargoArgs::parse(&a).expect("cargo");
        assert_eq!(c.workdir(cwd), PathBuf::from("/home/u/wt"));
        let a = argv(&["-Zunstable-options", "-C", "sub/crate", "test"]);
        let c = CargoArgs::parse(&a).expect("cargo");
        assert_eq!(c.workdir(cwd), PathBuf::from("/home/u/main/sub/crate"));
        let a = argv(&["test"]);
        let c = CargoArgs::parse(&a).expect("cargo");
        assert_eq!(c.workdir(cwd), PathBuf::from("/home/u/main"));
    }

    #[test]
    fn effective_cwd_canonicalizes_existing_chdir() -> std::io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let base = tmp.path().canonicalize()?;
        std::fs::create_dir_all(base.join("main"))?;
        std::fs::create_dir_all(base.join("wt"))?;
        let a = argv(&["-Zunstable-options", "-C", "../wt", "test"]);
        assert_eq!(effective_cwd(&base.join("main"), &a), base.join("wt"));
        let a = argv(&["test"]);
        assert_eq!(effective_cwd(&base.join("main"), &a), base.join("main"));
        let a = argv(&["-Zunstable-options", "-C", "missing", "test"]);
        assert_eq!(
            effective_cwd(&base.join("main"), &a),
            base.join("main/missing"),
            "a missing dir falls back to the lexical join"
        );
        let a: Vec<String> = ["make", "-C", "../wt"].map(String::from).to_vec();
        assert_eq!(effective_cwd(&base.join("main"), &a), base.join("main"));
        Ok(())
    }

    #[test]
    fn passthrough_reasons() {
        let table = &["metadata", "fmt"];
        assert_eq!(
            passthrough_reason(Head::Missing, table),
            Some(PassthroughReason::NoSubcommand)
        );
        assert_eq!(
            passthrough_reason(Head::Info("-V"), table),
            Some(PassthroughReason::InfoFlag("-V"))
        );
        assert_eq!(
            passthrough_reason(Head::Unrecognized("--bogus"), table),
            Some(PassthroughReason::UnrecognizedFlag("--bogus"))
        );
        assert_eq!(
            passthrough_reason(Head::Subcommand("fmt"), table),
            Some(PassthroughReason::NonBuildSubcommand("fmt"))
        );
        assert_eq!(passthrough_reason(Head::Subcommand("build"), table), None);
        assert_eq!(
            PassthroughReason::InfoFlag("--list").to_string(),
            "info flag --list"
        );
    }
}
