//! Actual invocation identity and conservative scope reconciliation.
use super::workspace::{WorkspaceCompilerUnit, WorkspaceRequiredUnit};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

/// Inspectable actual compiler arguments, independent of Cargo target identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompilerInvocation {
    /// SHA-256 over length-delimited cwd, compiler and ordered argument bytes.
    pub identity: String,
    /// Actual compiler working directory, not `CARGO_MANIFEST_DIR`.
    pub cwd: PathBuf,
    /// Exact ordered arguments, including cfg, target, crate types and codegen.
    pub arguments: Vec<String>,
    /// Evidence exceeded the 64 KiB retained argument budget (identity remains exact).
    pub arguments_truncated: bool,
}
impl CompilerInvocation {
    pub(super) fn new(cwd: PathBuf, compiler: &str, arguments: &[String]) -> Self {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut digest = Sha256::new();
        let cwd_text = cwd.to_string_lossy();
        for field in std::iter::once(cwd_text.as_ref())
            .chain(std::iter::once(compiler))
            .chain(arguments.iter().map(String::as_str))
        {
            digest.update((field.len() as u64).to_le_bytes());
            digest.update(field.as_bytes());
        }
        let mut identity = String::with_capacity(64);
        for byte in digest.finalize() {
            identity.push(char::from(HEX[usize::from(byte >> 4)]));
            identity.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
        let (arguments, arguments_truncated) = bounded_fields(arguments);
        Self {
            identity,
            cwd,
            arguments,
            arguments_truncated,
        }
    }
}
/// Rejection reason for a compiler invocation that ran and failed; the failure
/// itself is reported as a build blocker.
pub const FAILED_INVOCATION_REASON: &str =
    "selected compiler invocation failed; no absence observation available";

/// A rejected record is not proof that its scope or externs are absent.
#[derive(Debug, Clone, Serialize)]
pub struct RejectedCompilerInvocation {
    /// Scratch record locator; bounded evidence remains available after cleanup.
    pub record: PathBuf,
    /// Exact captured NUL fields when safely readable (manifest, package, compiler, args).
    pub fields: Vec<String>,
    /// Ordered fields were truncated to the 64 KiB evidence budget.
    pub fields_truncated: bool,
    /// Precise parsing, resolution or protocol failure.
    pub reason: String,
    /// Conservative set of required scopes invalidated by this record.
    pub affected_scopes: Vec<WorkspaceRequiredUnit>,
}

pub(super) fn bounded_fields(fields: &[String]) -> (Vec<String>, bool) {
    let mut budget = 64 * 1024;
    let mut retained = Vec::new();
    for field in fields {
        if field.len() + 1 > budget {
            return (retained, true);
        }
        budget -= field.len() + 1;
        retained.push(field.clone());
    }
    (retained, false)
}

pub(super) fn reconcile(
    units: Vec<WorkspaceCompilerUnit>,
    rejected: &[RejectedCompilerInvocation],
    diagnostics: &mut Vec<String>,
) -> Vec<WorkspaceCompilerUnit> {
    let mut scopes: BTreeMap<_, Vec<WorkspaceCompilerUnit>> = BTreeMap::new();
    for unit in units {
        scopes.entry(unit.scope.clone()).or_default().push(unit);
    }
    let mut accepted = Vec::new();
    for (scope, mut variants) in scopes {
        variants.sort_by(|a, b| a.invocation.identity.cmp(&b.invocation.identity));
        if rejected
            .iter()
            .any(|record| record.affected_scopes.contains(&scope))
        {
            continue;
        }
        let facts = |unit: &WorkspaceCompilerUnit| {
            unit.externs
                .iter()
                .map(|fact| {
                    (
                        fact.alias.clone(),
                        fact.package_id.clone(),
                        fact.artifact.clone(),
                        fact.artifact_identity.clone(),
                        fact.used,
                    )
                })
                .collect::<BTreeSet<_>>()
        };
        let mut identities: BTreeMap<&str, &WorkspaceCompilerUnit> = BTreeMap::new();
        let mut conflict = false;
        for variant in &variants {
            if let Some(previous) = identities.insert(&variant.invocation.identity, variant)
                && (previous.features != variant.features
                    || previous.source_files != variant.source_files
                    || previous.sysroot_externs != variant.sysroot_externs
                    || facts(previous) != facts(variant))
            {
                conflict = true;
            }
        }
        if conflict {
            diagnostics.push(format!("Conflicting identical compiler invocation for {} / {}; no scope conclusion accepted", scope.package, scope.target_name));
            continue;
        }
        // Keep real invocations, never synthesize an artifact/feature observation
        // by selecting a representative. A positive use is safe across variants;
        // an unused alias must be present in every accepted variant.
        let keys: BTreeSet<_> = variants
            .iter()
            .flat_map(|v| {
                v.externs
                    .iter()
                    .map(|f| (f.alias.clone(), f.package_id.clone()))
            })
            .collect();
        let incomplete = keys.iter().any(|(alias, package)| {
            let observations: Vec<_> = variants
                .iter()
                .map(|v| {
                    v.externs
                        .iter()
                        .filter(|f| &f.alias == alias && &f.package_id == package)
                        .collect::<Vec<_>>()
                })
                .collect();
            !observations.iter().flatten().any(|fact| fact.used)
                && observations.iter().any(Vec::is_empty)
        });
        if incomplete {
            diagnostics.push(format!("Non-unanimous extern inventory across compiler variants for {} / {}; no scope absence conclusion accepted", scope.package, scope.target_name));
        } else {
            accepted.extend(variants);
        }
    }
    accepted
}

#[cfg(test)]
mod tests {
    use super::super::CompilerExternUsage;
    use super::*;
    fn unit(arguments: &[&str], used: Option<bool>) -> WorkspaceCompilerUnit {
        WorkspaceCompilerUnit {
            invocation: CompilerInvocation::new(
                "/project".into(),
                "/toolchain/bin/rustc",
                &arguments
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect::<Vec<_>>(),
            ),
            scope: WorkspaceRequiredUnit {
                package_id: "package-id".into(),
                package: "package".into(),
                owner_manifest: "Cargo.toml".into(),
                source_path: "src/lib.rs".into(),
                target_name: "package".into(),
                target_kinds: BTreeSet::from(["lib".into()]),
                profile: "default".into(),
                test: false,
            },
            features: BTreeSet::new(),
            source_files: BTreeSet::from(["src/lib.rs".into()]),
            sysroot_externs: Vec::new(),
            externs: used
                .into_iter()
                .map(|used| CompilerExternUsage {
                    alias: "dep".into(),
                    package_id: "dep-id".into(),
                    artifact: "/target/libdep.rmeta".into(),
                    artifact_identity: "digest".into(),
                    used,
                })
                .collect(),
        }
    }
    #[test]
    fn invocation_identity_has_fixed_width_lowercase_sha256_encoding() {
        let invocation = unit(&["--cfg", "host", "-Cmetadata=a"], None).invocation;
        // Independently computed SHA-256 of little-endian u64 length-prefixed fields.
        assert_eq!(
            invocation.identity,
            "95106c38f8f295e3db745bd5d59cd2547752e023e112bcff33b88ef310128f33"
        );
        assert_eq!(invocation.identity.len(), 64);
        assert!(
            invocation
                .identity
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        );
    }

    #[test]
    fn invocation_identity_covers_order_cwd_target_and_codegen() {
        let original = unit(&["--cfg", "host", "-Cmetadata=a"], None);
        for args in [
            &["--cfg", "target", "-Cmetadata=a"][..],
            &["--cfg", "host", "-Cmetadata=b"],
            &["-Cmetadata=a", "--cfg", "host"],
        ] {
            assert_ne!(
                original.invocation.identity,
                unit(args, None).invocation.identity
            );
        }
        let other = CompilerInvocation::new(
            "/other".into(),
            "/toolchain/bin/rustc",
            &original.invocation.arguments,
        );
        assert_ne!(original.invocation.identity, other.identity);
    }
    #[test]
    fn legitimate_variants_keep_exact_facts_without_first_or_last_wins() {
        let a = unit(&["--cfg=host"], Some(false));
        let b = unit(&["--cfg=target"], Some(true));
        for variants in [vec![a.clone(), b.clone()], vec![b, a]] {
            let mut diagnostics = Vec::new();
            let result = reconcile(variants, &[], &mut diagnostics);
            assert_eq!(result.len(), 2);
            assert!(result.iter().any(|v| v.externs[0].used));
            assert!(result.iter().any(|v| !v.externs[0].used));
            assert_eq!(diagnostics, Vec::<String>::new());
        }
    }
    #[test]
    fn identical_invocation_conflicts_invalidate_both_orders() {
        let a = unit(&["--cfg=host"], Some(false));
        let b = unit(&["--cfg=host"], Some(true));
        for variants in [vec![a.clone(), b.clone()], vec![b, a]] {
            let mut diagnostics = Vec::new();
            assert!(reconcile(variants, &[], &mut diagnostics).is_empty());
            assert_eq!(diagnostics.len(), 1);
        }
    }
    #[test]
    fn missing_alias_or_rejected_variant_cannot_prove_absence() {
        let a = unit(&["--cfg=host"], Some(false));
        let b = unit(&["--cfg=target"], None);
        assert!(reconcile(vec![a.clone(), b], &[], &mut Vec::new()).is_empty());
        let rejected = RejectedCompilerInvocation {
            record: "failed.args".into(),
            fields: Vec::new(),
            fields_truncated: false,
            reason: "unsupported variant".into(),
            affected_scopes: vec![a.scope.clone()],
        };
        assert!(reconcile(vec![a], &[rejected], &mut Vec::new()).is_empty());
    }
    #[test]
    fn unanimous_unused_variants_remain_usable_and_evidence_is_bounded() {
        assert_eq!(
            reconcile(
                vec![unit(&["host"], Some(false)), unit(&["target"], Some(false))],
                &[],
                &mut Vec::new()
            )
            .len(),
            2
        );
        let arguments = vec!["small".to_owned(), "x".repeat(65536)];
        let invocation = CompilerInvocation::new("/project".into(), "/rustc", &arguments);
        assert!(invocation.arguments_truncated);
        assert_eq!(invocation.arguments, ["small"]);
        assert_ne!(
            invocation.identity,
            CompilerInvocation::new("/project".into(), "/rustc", &["small".into()]).identity
        );
        assert_eq!(bounded_fields(&arguments), (vec!["small".into()], true));
    }
}
