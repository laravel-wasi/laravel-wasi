/// How much a command writes, selected by the global `-q` and `-v` flags.
///
/// The levels are ordered from `Quiet` to `Debug`, and each level writes everything that the
/// levels below it write. `Quiet` writes only errors.
///
/// ```no_run
/// # fn example(console: &laravel::console::Console) {
/// use laravel::console::Verbosity;
///
/// assert_eq!(console.is_verbose(), console.verbosity() >= Verbosity::Verbose);
/// # }
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub enum Verbosity {
    /// Only errors, with `-q` or `--quiet`.
    Quiet,
    /// Normal output. This is the default level.
    #[default]
    Normal,
    /// Normal output and [`Console::verbose`](super::Console::verbose) lines, with `-v`.
    Verbose,
    /// Everything `Verbose` writes, and [`Console::very_verbose`](super::Console::very_verbose)
    /// lines, with `-vv`.
    VeryVerbose,
    /// Everything `VeryVerbose` writes, and [`Console::debug`](super::Console::debug) lines, with
    /// `-vvv` or more.
    Debug,
}

impl Verbosity {
    pub(super) fn from_matches(matches: &clap::ArgMatches) -> Self {
        if matches.get_flag("quiet") {
            Self::Quiet
        } else {
            match verbose_count(matches) {
                0 => Self::Normal,
                1 => Self::Verbose,
                2 => Self::VeryVerbose,
                _ => Self::Debug,
            }
        }
    }
}

pub(super) fn verbose_count(matches: &clap::ArgMatches) -> u8 {
    let mut count = 0u8;
    let mut current = matches;
    loop {
        count = count.saturating_add(current.get_count("verbose"));
        match current.subcommand() {
            Some((_, child)) => current = child,
            None => return count,
        }
    }
}
