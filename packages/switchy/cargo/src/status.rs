//! How much of a workspace its simulations cover.
//!
//! [`Status::of`] gives every crate of a product workspace a [`State`] from what the
//! simulations link and what each crate's manifest says of it, with the uncontrolled things the
//! crates that do not run yet reach: what stands between them and a simulation.
//!
//! A committed record of the covered crates ([`Status::record`]) turns it into a ratchet:
//! [`Status::slips`] names every crate that covers less than its record says.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::{self, Write as _},
    path::Path,
};

use cargo_metadata::{MetadataCommand, TargetKind};

use crate::{
    graph,
    manifest::Rules,
    scan::{self, Finding},
};

/// How far simulations cover a crate, from least to most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    /// No simulation links it.
    Uncovered,
    /// Linked, but claimed never to run (`runs = false`).
    Linked,
    /// Only some of its files run (`only`).
    Partial,
    /// It runs in a simulation, scanned whole.
    Simulated,
}

impl State {
    /// Every state, from most covered to least.
    pub const ALL: [Self; 4] = [
        Self::Simulated,
        Self::Partial,
        Self::Linked,
        Self::Uncovered,
    ];

    /// Its name in reports and records.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Uncovered => "uncovered",
            Self::Linked => "linked",
            Self::Partial => "partial",
            Self::Simulated => "simulated",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.name() == name)
    }
}

/// One crate's coverage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrateStatus {
    /// How far simulations cover it.
    pub state: State,
    /// The simulations that link it.
    pub simulations: BTreeSet<String>,
    /// What it reaches that no seed controls, with how many lines do, when it does not run (or
    /// not wholly).
    pub blockers: BTreeMap<String, usize>,
}

/// The coverage of a workspace's crates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// Each library or binary crate, by name.
    pub crates: BTreeMap<String, CrateStatus>,
}

/// Report the coverage the workspace at `manifest_path` is configured to measure (`[status]` in
/// its `determinism.toml`), against its record, or with `update` write the record.
///
/// Returns the report, and whether nothing slipped.
///
/// # Errors
///
/// * If `[status]` is missing, or a workspace, crate or the record cannot be read
/// * If the record cannot be written
pub fn check(manifest_path: &Path, update: bool) -> Result<(String, bool), String> {
    let config = crate::workspace_config(manifest_path)?;
    let measured = config
        .status
        .as_ref()
        .ok_or("determinism.toml has no [status]")?;
    let dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    let record_path = dir.join(&measured.record);
    let status = Status::of(
        &dir.join(&measured.product),
        manifest_path,
        &measured.simulations,
        &config.forbid,
    )?;
    let mut text = status.to_string();
    if update {
        std::fs::write(&record_path, status.record())
            .map_err(|e| format!("{}: {e}", record_path.display()))?;
        let _ = write!(text, "\nwrote {}", record_path.display());
        return Ok((text, true));
    }
    let record = std::fs::read_to_string(&record_path)
        .map_err(|e| format!("{}: {e} (write it with --update)", record_path.display()))?;
    let slips = status.slips(&record)?;
    for (name, was, now) in &slips {
        let _ = write!(
            text,
            "\nSLIPPED: {name} was {}, and is now {}",
            was.name(),
            now.map_or("gone from the workspace", State::name)
        );
    }
    let gains = status.gains(&record);
    if !gains.is_empty() {
        let _ = write!(
            text,
            "\nnewly covered, not recorded yet (--update): {}",
            gains.join(", ")
        );
    }
    if !slips.is_empty() {
        let _ = write!(
            text,
            "\ncoverage SLIPPED: cover the crate again, or record why not by running --update \
             and explaining the change where it is reviewed"
        );
    }
    Ok((text, slips.is_empty()))
}

/// The findings, counted by what they reach.
fn count(findings: &[Finding]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for finding in findings {
        *counts.entry(finding.what.clone()).or_insert(0) += 1;
    }
    counts
}

impl Status {
    /// The coverage of the workspace at `product` by the simulation packages `simulations` of
    /// the workspace at `manifest_path`, `forbid` being its configuration's extra patterns.
    ///
    /// # Errors
    ///
    /// * If either workspace's metadata cannot be resolved
    /// * If a crate's rules or sources cannot be read
    pub fn of(
        product: &Path,
        manifest_path: &Path,
        simulations: &[String],
        forbid: &[String],
    ) -> Result<Self, String> {
        // What no simulation controls: a pattern one of them allows does not stand in the way.
        let mut forbidden = graph::Graph::default().forbidden(forbid);
        let mut linked: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for simulation in simulations {
            let graph = graph::resolve(manifest_path, simulation)?;
            let in_this = graph.forbidden(forbid);
            forbidden.retain(|pattern| in_this.contains(pattern));
            for krate in graph.local {
                linked
                    .entry(krate.name)
                    .or_default()
                    .insert(simulation.clone());
            }
        }

        let metadata = MetadataCommand::new()
            .manifest_path(product)
            .no_deps()
            .exec()
            .map_err(|e| format!("cargo metadata: {e}"))?;
        let mut status = Self::default();
        for package in metadata.workspace_packages() {
            // Compile-time code runs in no simulation; examples and test-only packages are
            // not product code.
            let runs = package.targets.iter().any(|target| {
                target.kind.iter().any(|kind| {
                    matches!(
                        kind,
                        TargetKind::Lib
                            | TargetKind::RLib
                            | TargetKind::DyLib
                            | TargetKind::CDyLib
                            | TargetKind::StaticLib
                            | TargetKind::Bin
                    )
                })
            });
            let Some(dir) = package.manifest_path.parent().filter(|_| runs) else {
                continue;
            };
            let src = dir.as_std_path().join("src");
            let name = package.name.to_string();
            let rules = Rules::from_metadata(&package.metadata, &src)
                .map_err(|e| format!("{name}: {e}"))?;
            let simulations = linked.remove(&name).unwrap_or_default();
            let state = if simulations.is_empty() {
                State::Uncovered
            } else if !rules.runs {
                State::Linked
            } else if rules.only.is_empty() {
                State::Simulated
            } else {
                State::Partial
            };
            let blockers = if state == State::Simulated || !src.is_dir() {
                BTreeMap::new()
            } else {
                // The whole crate, whatever part of it runs now.
                let whole = Rules {
                    runs: true,
                    reason: None,
                    only: Vec::new(),
                    ..rules
                };
                let features = package.features.keys().cloned().collect();
                let findings = scan::scan(&src, &whole, &forbidden, &features)
                    .map_err(|e| format!("{name}: cannot read src/: {e}"))?;
                count(&findings)
            };
            status.crates.insert(
                name,
                CrateStatus {
                    state,
                    simulations,
                    blockers,
                },
            );
        }
        Ok(status)
    }

    /// How many crates are in `state`.
    #[must_use]
    pub fn count(&self, state: State) -> usize {
        self.crates
            .values()
            .filter(|krate| krate.state == state)
            .count()
    }

    /// The record of what is covered now, to commit: a line `STATE NAME` for each crate that
    /// runs, wholly or in part.
    #[must_use]
    pub fn record(&self) -> String {
        let mut text = String::from(
            "# The crates simulations run, which may only grow (switchy_cargo's status).\n",
        );
        for (name, krate) in &self.crates {
            if krate.state >= State::Partial {
                let _ = writeln!(text, "{} {name}", krate.state.name());
            }
        }
        text
    }

    /// Each crate covered less than `record` says: its name, its recorded state, and its state
    /// now (`None` when the workspace no longer has it).
    ///
    /// # Errors
    ///
    /// * If a line of `record` is not `STATE NAME`
    pub fn slips(&self, record: &str) -> Result<Vec<(String, State, Option<State>)>, String> {
        let mut slips = Vec::new();
        for (line, was, name) in entries(record) {
            let was = was.ok_or_else(|| format!("not `STATE NAME`: {line:?}"))?;
            let now = self.crates.get(name).map(|krate| krate.state);
            if now.is_none_or(|now| now < was) {
                slips.push((name.to_owned(), was, now));
            }
        }
        Ok(slips)
    }

    /// The crates covered more than `record` says.
    #[must_use]
    pub fn gains(&self, record: &str) -> Vec<String> {
        let recorded: BTreeMap<&str, State> = entries(record)
            .filter_map(|(_, state, name)| Some((name, state?)))
            .collect();
        self.crates
            .iter()
            .filter(|(name, krate)| {
                krate.state >= State::Partial
                    && recorded
                        .get(name.as_str())
                        .is_none_or(|was| krate.state > *was)
            })
            .map(|(name, _)| name.clone())
            .collect()
    }
}

/// A record's lines: each with its state (if it parses) and crate name.
fn entries(record: &str) -> impl Iterator<Item = (&str, Option<State>, &str)> {
    record
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (state, name) = line.split_once(' ').unwrap_or((line, ""));
            let state = State::parse(state).filter(|_| !name.trim().is_empty());
            (line, state, name.trim())
        })
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for state in State::ALL {
            let mut crates: Vec<_> = self
                .crates
                .iter()
                .filter(|(_, krate)| krate.state == state)
                .collect();
            if crates.is_empty() {
                continue;
            }
            // The nearest to being covered first.
            crates.sort_by_key(|(_, krate)| krate.blockers.values().sum::<usize>());
            writeln!(f, "{} ({}):", state.name(), crates.len())?;
            for (name, krate) in crates {
                write!(f, "  {name}")?;
                if !krate.simulations.is_empty() {
                    let names: Vec<_> = krate.simulations.iter().map(String::as_str).collect();
                    write!(f, " [{}]", names.join(", "))?;
                }
                if state != State::Simulated {
                    let mut blockers: Vec<_> = krate.blockers.iter().collect();
                    blockers.sort_by_key(|(what, lines)| (std::cmp::Reverse(**lines), *what));
                    let total: usize = krate.blockers.values().sum();
                    if total == 0 {
                        write!(f, ": nothing uncontrolled")?;
                    } else {
                        let shown: Vec<_> = blockers
                            .iter()
                            .take(4)
                            .map(|(what, lines)| format!("{what} x{lines}"))
                            .collect();
                        write!(f, ": {total} uncontrolled lines ({}", shown.join(", "))?;
                        if blockers.len() > shown.len() {
                            write!(f, ", and {} more", blockers.len() - shown.len())?;
                        }
                        write!(f, ")")?;
                    }
                }
                writeln!(f)?;
            }
        }
        let total = self.crates.len();
        write!(f, "{total} crates:")?;
        for (index, state) in State::ALL.into_iter().enumerate() {
            let comma = if index == 0 { "" } else { "," };
            write!(f, "{comma} {} {}", self.count(state), state.name())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn status(crates: &[(&str, State)]) -> Status {
        Status {
            crates: crates
                .iter()
                .map(|(name, state)| {
                    (
                        (*name).to_owned(),
                        CrateStatus {
                            state: *state,
                            simulations: BTreeSet::new(),
                            blockers: BTreeMap::new(),
                        },
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn a_record_holds_only_what_runs_and_reads_back_without_slips() {
        let now = status(&[
            ("a", State::Simulated),
            ("b", State::Partial),
            ("c", State::Linked),
            ("d", State::Uncovered),
        ]);
        let record = now.record();
        let lines: Vec<_> = record.lines().skip(1).collect();
        assert_eq!(lines, ["simulated a", "partial b"]);
        assert_eq!(now.slips(&record), Ok(vec![]));
        assert_eq!(now.gains(&record), Vec::<String>::new());
    }

    #[test]
    fn losing_coverage_or_the_crate_is_a_slip_and_gaining_it_is_not() {
        let record = "simulated a\nsimulated gone\npartial b\n";
        let now = status(&[
            ("a", State::Partial),
            ("b", State::Simulated),
            ("c", State::Simulated),
        ]);
        assert_eq!(
            now.slips(record),
            Ok(vec![
                ("a".to_owned(), State::Simulated, Some(State::Partial)),
                ("gone".to_owned(), State::Simulated, None),
            ])
        );
        assert_eq!(now.gains(record), ["b", "c"]);
    }

    #[test]
    fn a_malformed_record_is_an_error() {
        let now = status(&[]);
        assert!(now.slips("simulated").is_err());
        assert!(now.slips("covered a").is_err());
    }

    /// This workspace, as covered by a package of its own: the package runs, and what it
    /// links runs with it.
    #[test]
    fn a_workspace_is_covered_by_what_its_simulations_link() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Cargo.toml");
        let status = Status::of(&root, &root, &["switchy_simulation".to_owned()], &[]).unwrap();
        assert_eq!(
            status.crates["switchy_simulation"].simulations,
            BTreeSet::from(["switchy_simulation".to_owned()])
        );
        let uncovered = &status.crates["moosicbox_server"];
        assert_eq!(uncovered.state, State::Uncovered);
        assert!(!uncovered.blockers.is_empty());
    }
}
