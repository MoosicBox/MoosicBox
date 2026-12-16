---
# Partial: Rust Verification Checklist
# Expected variables (with defaults)
package_name: ''
run_tests: true
run_doc_check: false
---

## Verification (MANDATORY)

Before creating ANY commit, you MUST run:

1. Run `clippier fmt`
2. Run `cargo clippy --all-targets -- -D warnings`
3. Run `~/.cargo/bin/clippier machete check` from workspace root
   ${run_tests && package_name ? '4. Run `cargo test -p ' + package_name + '` to verify tests pass' : ''}
${run_doc_check && package_name ? (run_tests && package_name ? '5' : '4') + '. Run `cargo doc -p ' + package_name + ' --no-deps` to verify docs build' : ''}

If ANY check fails, fix the issues before committing.
NEVER commit code that doesn't pass all checks.
