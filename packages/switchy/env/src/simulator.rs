//! Simulator environment for testing.
//!
//! This module provides a configurable environment with deterministic defaults
//! for testing. It maintains its own set of environment variables separate from
//! the system environment, allowing for controlled and reproducible tests.
//!
//! Outside a simulation run, the simulator starts from the real environment variables and
//! adds simulator-specific defaults for common configuration values.
//!
//! Inside a run ([`switchy_simulation::in_run`]) the environment is sealed: each run gets its
//! own, holding only the host's `SIMULATOR_*` variables, those the simulation passes through
//! ([`pass_through`]), and the defaults, unless the run chose its variables with [`isolate`].
//! A run then reads the same environment wherever it executes, and runs never see each
//! other's changes.
//!
//! # Examples
//!
//! ```rust
//! # #[cfg(feature = "simulator")]
//! # {
//! use switchy_env::simulator::{set_var, var, reset};
//!
//! // Set a test variable
//! set_var("DATABASE_URL", "sqlite::memory:");
//!
//! // Access it like normal
//! let db_url = var("DATABASE_URL").unwrap();
//! assert_eq!(db_url, "sqlite::memory:");
//!
//! // Reset to defaults
//! reset();
//! # }
//! ```

use crate::{EnvError, EnvProvider, Result};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

/// Simulator environment provider with configurable variables
pub struct SimulatorEnv {
    vars: Arc<RwLock<BTreeMap<String, String>>>,
    /// The variables [`SimulatorEnv::reset`] starts again from (before the defaults).
    base: fn() -> BTreeMap<String, String>,
}

/// Every variable of the host.
fn host_vars() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

/// The host's variables a sealed run may see: `SIMULATOR_*`, and those passed through.
fn sealed_vars() -> BTreeMap<String, String> {
    let passed = PASSED_THROUGH
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::env::vars()
        .filter(|(name, _)| name.starts_with("SIMULATOR_") || passed.contains(name))
        .collect()
}

/// Host variables runs may read besides `SIMULATOR_*` ([`pass_through`]).
static PASSED_THROUGH: RwLock<std::collections::BTreeSet<String>> =
    RwLock::new(std::collections::BTreeSet::new());

/// Let simulation runs read these host variables (besides `SIMULATOR_*`, which they always
/// may). Call it before runs start; a sealed run reads the host's values when it first reads
/// its environment.
pub fn pass_through<S: Into<String>>(names: impl IntoIterator<Item = S>) {
    PASSED_THROUGH
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .extend(names.into_iter().map(Into::into));
}

impl SimulatorEnv {
    /// Creates a new simulator environment provider with default values
    ///
    /// Initializes the environment with real environment variables and adds
    /// simulator-specific defaults for testing and deterministic behavior.
    #[must_use]
    pub fn new() -> Self {
        Self::from_base(host_vars)
    }

    /// An environment of `base`'s variables plus the simulator defaults.
    fn from_base(base: fn() -> BTreeMap<String, String>) -> Self {
        let mut vars = base();
        Self::set_simulator_defaults(&mut vars);
        Self {
            vars: Arc::new(RwLock::new(vars)),
            base,
        }
    }

    /// Set a variable for testing
    ///
    /// # Panics
    ///
    /// * If the internal `RwLock` is poisoned
    pub fn set_var(&self, name: &str, value: &str) {
        let mut vars = self.vars.write().unwrap();
        vars.insert(name.to_string(), value.to_string());
    }

    /// Remove a variable
    ///
    /// # Panics
    ///
    /// * If the internal `RwLock` is poisoned
    pub fn remove_var(&self, name: &str) {
        let mut vars = self.vars.write().unwrap();
        vars.remove(name);
    }

    /// Clear all variables
    ///
    /// # Panics
    ///
    /// * If the internal `RwLock` is poisoned
    pub fn clear(&self) {
        let mut vars = self.vars.write().unwrap();
        vars.clear();
    }

    /// Reset to defaults
    ///
    /// # Panics
    ///
    /// * If the internal `RwLock` is poisoned
    pub fn reset(&self) {
        let mut vars = self.vars.write().unwrap();
        vars.clear();

        // Reload the variables this environment starts from
        vars.extend((self.base)());
        drop(vars);

        // Reacquire lock for setting defaults
        let mut vars = self.vars.write().unwrap();
        Self::set_simulator_defaults(&mut vars);
    }

    fn set_simulator_defaults(vars: &mut BTreeMap<String, String>) {
        // Set deterministic defaults for common variables
        vars.entry("SIMULATOR_SEED".to_string())
            .or_insert_with(|| "12345".to_string());
        vars.entry("SIMULATOR_UUID_SEED".to_string())
            .or_insert_with(|| "54321".to_string());
        vars.entry("SIMULATOR_EPOCH_OFFSET".to_string())
            .or_insert_with(|| "0".to_string());
        vars.entry("SIMULATOR_STEP_MULTIPLIER".to_string())
            .or_insert_with(|| "1".to_string());
        vars.entry("SIMULATOR_RUNS".to_string())
            .or_insert_with(|| "1".to_string());
        vars.entry("SIMULATOR_MAX_PARALLEL".to_string())
            .or_insert_with(|| "1".to_string());
        vars.entry("SIMULATOR_DURATION".to_string())
            .or_insert_with(|| "60".to_string());

        // Database defaults for testing
        vars.entry("DATABASE_URL".to_string())
            .or_insert_with(|| "sqlite::memory:".to_string());
        vars.entry("DB_HOST".to_string())
            .or_insert_with(|| "localhost".to_string());
        vars.entry("DB_NAME".to_string())
            .or_insert_with(|| "test_db".to_string());
        vars.entry("DB_USER".to_string())
            .or_insert_with(|| "test_user".to_string());
        vars.entry("DB_PASSWORD".to_string())
            .or_insert_with(|| "test_password".to_string());

        // Service defaults
        vars.entry("PORT".to_string())
            .or_insert_with(|| "8080".to_string());
        vars.entry("SSL_PORT".to_string())
            .or_insert_with(|| "8443".to_string());

        // Debug defaults
        vars.entry("DEBUG_RENDERER".to_string())
            .or_insert_with(|| "0".to_string());
        vars.entry("TOKIO_CONSOLE".to_string())
            .or_insert_with(|| "0".to_string());

        log::debug!(
            "Set simulator environment defaults: {} variables",
            vars.len()
        );
    }
}

impl Default for SimulatorEnv {
    fn default() -> Self {
        Self::new()
    }
}

impl EnvProvider for SimulatorEnv {
    /// Get an environment variable as a string
    ///
    /// # Errors
    ///
    /// * If the environment variable is not found
    ///
    /// # Panics
    ///
    /// * If the internal `RwLock` is poisoned
    fn var(&self, name: &str) -> Result<String> {
        let vars = self.vars.read().unwrap();
        vars.get(name)
            .cloned()
            .ok_or_else(|| EnvError::NotFound(name.to_string()))
    }

    /// Get all environment variables
    ///
    /// # Panics
    ///
    /// * If the internal `RwLock` is poisoned
    fn vars(&self) -> BTreeMap<String, String> {
        let vars = self.vars.read().unwrap();
        vars.clone()
    }
}

static PROVIDER: std::sync::LazyLock<Arc<SimulatorEnv>> =
    std::sync::LazyLock::new(|| Arc::new(SimulatorEnv::new()));

/// The current simulation run's own environment, when [`isolate`] gave it one.
struct Isolated(RwLock<Option<Arc<SimulatorEnv>>>);

/// A simulation run's sealed environment, made on its first read.
struct Sealed(Arc<SimulatorEnv>);

/// The provider this thread reads: its simulation run's isolated environment if the run has
/// one, else the run's sealed environment, and outside a run the process-wide simulated
/// environment.
fn provider() -> Arc<SimulatorEnv> {
    let isolated = switchy_simulation::process::state_with(|| Isolated(RwLock::new(None)))
        .0
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    isolated.unwrap_or_else(|| {
        if switchy_simulation::in_run() {
            Arc::clone(
                &switchy_simulation::process::state_with(|| {
                    Sealed(Arc::new(SimulatorEnv::from_base(sealed_vars)))
                })
                .0,
            )
        } else {
            Arc::clone(&PROVIDER)
        }
    })
}

/// Give the current simulation run (its `switchy_simulation` context), or the current process
/// of one (`switchy_simulation::process`), an environment of its own, holding exactly `vars`.
///
/// Every read and write on threads of that run then sees only
/// these variables, never the host's, so a run does not depend on where it is executed and
/// concurrent runs do not see each other's changes.
pub fn isolate(vars: impl IntoIterator<Item = (String, String)>) {
    let env = SimulatorEnv {
        vars: Arc::new(RwLock::new(vars.into_iter().collect())),
        base: BTreeMap::new,
    };
    *switchy_simulation::process::state_with(|| Isolated(RwLock::new(None)))
        .0
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(env));
}

/// Whether the current simulation run, or its current process, has an environment of its own (see [`isolate`]).
#[must_use]
pub fn is_isolated() -> bool {
    switchy_simulation::process::state_with(|| Isolated(RwLock::new(None)))
        .0
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some()
}

/// The program's arguments, the first of which names it (see [`std::env::args_os`]): those of
/// the current simulated process, or of this one outside any.
#[must_use]
pub fn args_os() -> std::vec::IntoIter<std::ffi::OsString> {
    switchy_simulation::process::current()
        .map_or_else(
            || std::env::args_os().collect(),
            |process| process.args().to_vec(),
        )
        .into_iter()
}

/// The program's file (see [`std::env::current_exe`]): that of the current simulated process,
/// or of this one outside any.
///
/// # Errors
///
/// * As [`std::env::current_exe`], outside a simulated process
pub fn current_exe() -> std::io::Result<std::path::PathBuf> {
    switchy_simulation::process::current().map_or_else(std::env::current_exe, |process| {
        Ok(process.executable().to_owned())
    })
}

/// The working directory (see [`std::env::current_dir`]): that of the current simulated process,
/// or of this one outside any.
///
/// # Errors
///
/// * As [`std::env::current_dir`], outside a simulated process
pub fn current_dir() -> std::io::Result<std::path::PathBuf> {
    switchy_simulation::process::current().map_or_else(std::env::current_dir, |process| {
        Ok(process.current_dir().to_owned())
    })
}

/// The directory for temporary files (see [`std::env::temp_dir`]): what `TMPDIR` names in the
/// run's environment, or `/tmp`.
#[must_use]
pub fn temp_dir() -> std::path::PathBuf {
    var_os("TMPDIR").map_or_else(|| "/tmp".into(), Into::into)
}

/// Every environment variable, as [`std::env::vars_os`] gives them.
#[must_use]
pub fn vars_os() -> BTreeMap<std::ffi::OsString, std::ffi::OsString> {
    provider()
        .vars()
        .into_iter()
        .map(|(name, value)| (name.into(), value.into()))
        .collect()
}

/// Get an environment variable as an `OsString`, as [`std::env::var_os`] does
#[must_use]
pub fn var_os(name: &str) -> Option<std::ffi::OsString> {
    provider().var(name).ok().map(Into::into)
}

/// Get an environment variable as a string
///
/// # Errors
///
/// * If the environment variable is not found
///
/// # Panics
///
/// * If the internal `RwLock` is poisoned
pub fn var(name: &str) -> Result<String> {
    provider().var(name)
}

/// Get an environment variable with a default value
#[must_use]
pub fn var_or(name: &str, default: &str) -> String {
    provider().var_or(name, default)
}

/// Get an environment variable parsed as a specific type
///
/// # Errors
///
/// * If the environment variable is not found
/// * If the environment variable value cannot be parsed to the target type
pub fn var_parse<T>(name: &str) -> Result<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    provider().var_parse(name)
}

/// Get an environment variable parsed with a default value
#[must_use]
pub fn var_parse_or<T>(name: &str, default: T) -> T
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    provider().var_parse_or(name, default)
}

/// Get an optional environment variable parsed as a specific type
///
/// # Returns
///
/// * `Ok(Some(value))` if the variable exists and parses successfully
/// * `Ok(None)` if the variable doesn't exist
/// * `Err(EnvError::ParseError)` if the variable exists but can't be parsed
///
/// # Errors
///
/// * If the environment variable exists but cannot be parsed to the target type
pub fn var_parse_opt<T>(name: &str) -> Result<Option<T>>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    provider().var_parse_opt(name)
}

/// Check if an environment variable exists
#[must_use]
pub fn var_exists(name: &str) -> bool {
    provider().var_exists(name)
}

/// Get all environment variables
///
/// # Panics
///
/// * If the internal `RwLock` is poisoned
#[must_use]
pub fn vars() -> BTreeMap<String, String> {
    provider().vars()
}

/// Set a variable for testing (simulator only)
///
/// # Panics
///
/// * If the internal `RwLock` is poisoned
pub fn set_var(name: &str, value: &str) {
    provider().set_var(name, value);
}

/// Remove a variable (simulator only)
///
/// # Panics
///
/// * If the internal `RwLock` is poisoned
pub fn remove_var(name: &str) {
    provider().remove_var(name);
}

/// Clear all variables (simulator only)
///
/// # Panics
///
/// * If the internal `RwLock` is poisoned
pub fn clear() {
    provider().clear();
}

/// Reset to defaults (simulator only)
///
/// # Panics
///
/// * If the internal `RwLock` is poisoned
pub fn reset() {
    provider().reset();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EnvProvider;
    use serial_test::serial;

    // Note: All tests in this module use #[serial] because they interact with the global
    // PROVIDER singleton (LazyLock<SimulatorEnv>). This global state contains a BTreeMap
    // of environment variables that is shared across all tests.
    //
    // Running these tests in parallel causes race conditions where:
    // 1. test_global_vars() and test_global_clear() call clear() which removes ALL variables
    // 2. test_global_reset() calls reset() which restores defaults and removes custom vars
    // 3. These operations can occur while other tests are setting/reading variables
    //
    // The serial_test crate ensures these tests run one at a time, preventing interference.

    #[test_log::test]
    #[serial]
    fn test_simulator_env_new_has_defaults() {
        let env = SimulatorEnv::new();
        assert_eq!(env.var("SIMULATOR_SEED").unwrap(), "12345");
        assert_eq!(env.var("SIMULATOR_UUID_SEED").unwrap(), "54321");
        assert_eq!(env.var("PORT").unwrap(), "8080");
        assert_eq!(env.var("DATABASE_URL").unwrap(), "sqlite::memory:");
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_set_and_get_var() {
        let env = SimulatorEnv::new();
        env.set_var("TEST_VAR", "test_value");
        assert_eq!(env.var("TEST_VAR").unwrap(), "test_value");
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_set_var_overwrites() {
        let env = SimulatorEnv::new();
        env.set_var("TEST_VAR", "first");
        env.set_var("TEST_VAR", "second");
        assert_eq!(env.var("TEST_VAR").unwrap(), "second");
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_remove_var() {
        let env = SimulatorEnv::new();
        env.set_var("TEST_VAR", "test_value");
        assert_eq!(env.var("TEST_VAR").unwrap(), "test_value");

        env.remove_var("TEST_VAR");
        assert!(matches!(
            env.var("TEST_VAR"),
            Err(EnvError::NotFound(ref name)) if name == "TEST_VAR"
        ));
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_clear() {
        let env = SimulatorEnv::new();
        env.set_var("TEST_VAR", "test_value");

        env.clear();

        // After clear, even defaults should be gone
        assert!(matches!(
            env.var("SIMULATOR_SEED"),
            Err(EnvError::NotFound(_))
        ));
        assert!(matches!(env.var("TEST_VAR"), Err(EnvError::NotFound(_))));
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_reset() {
        let env = SimulatorEnv::new();
        env.set_var("CUSTOM_VAR", "custom_value");
        env.set_var("PORT", "9999");

        env.reset();

        // Custom variable should be gone
        assert!(matches!(env.var("CUSTOM_VAR"), Err(EnvError::NotFound(_))));

        // Default should be restored
        assert_eq!(env.var("PORT").unwrap(), "8080");
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_var_or_with_existing() {
        let env = SimulatorEnv::new();
        env.set_var("TEST_VAR", "actual_value");
        assert_eq!(env.var_or("TEST_VAR", "default"), "actual_value");
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_var_or_with_missing() {
        let env = SimulatorEnv::new();
        assert_eq!(env.var_or("MISSING_VAR", "default_value"), "default_value");
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_var_parse_success() {
        let env = SimulatorEnv::new();
        env.set_var("NUMBER", "42");
        let result: i32 = env.var_parse("NUMBER").unwrap();
        assert_eq!(result, 42);
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_var_parse_error() {
        let env = SimulatorEnv::new();
        env.set_var("NOT_A_NUMBER", "abc");
        let result: Result<i32> = env.var_parse("NOT_A_NUMBER");
        assert!(matches!(result, Err(EnvError::ParseError(_, _))));
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_var_parse_not_found() {
        let env = SimulatorEnv::new();
        let result: Result<i32> = env.var_parse("MISSING");
        assert!(matches!(result, Err(EnvError::NotFound(_))));
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_var_parse_or_with_valid() {
        let env = SimulatorEnv::new();
        env.set_var("NUMBER", "100");
        let result: i32 = env.var_parse_or("NUMBER", 42);
        assert_eq!(result, 100);
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_var_parse_or_with_invalid() {
        let env = SimulatorEnv::new();
        env.set_var("NOT_A_NUMBER", "xyz");
        let result: i32 = env.var_parse_or("NOT_A_NUMBER", 42);
        assert_eq!(result, 42);
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_var_parse_or_with_missing() {
        let env = SimulatorEnv::new();
        let result: i32 = env.var_parse_or("MISSING", 42);
        assert_eq!(result, 42);
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_var_parse_opt_some() {
        let env = SimulatorEnv::new();
        env.set_var("NUMBER", "123");
        let result: Option<i32> = env.var_parse_opt("NUMBER").unwrap();
        assert_eq!(result, Some(123));
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_var_parse_opt_none() {
        let env = SimulatorEnv::new();
        let result: Option<i32> = env.var_parse_opt("MISSING").unwrap();
        assert_eq!(result, None);
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_var_parse_opt_parse_error() {
        let env = SimulatorEnv::new();
        env.set_var("NOT_A_NUMBER", "not_an_int");
        let result: Result<Option<i32>> = env.var_parse_opt("NOT_A_NUMBER");
        assert!(matches!(result, Err(EnvError::ParseError(_, _))));
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_var_exists_true() {
        let env = SimulatorEnv::new();
        env.set_var("EXISTS", "yes");
        assert!(env.var_exists("EXISTS"));
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_var_exists_false() {
        let env = SimulatorEnv::new();
        assert!(!env.var_exists("DOES_NOT_EXIST"));
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_vars() {
        let env = SimulatorEnv::new();
        env.clear();
        env.set_var("VAR1", "value1");
        env.set_var("VAR2", "value2");

        let vars = env.vars();
        assert_eq!(vars.get("VAR1").map(String::as_str), Some("value1"));
        assert_eq!(vars.get("VAR2").map(String::as_str), Some("value2"));
        assert_eq!(vars.len(), 2);
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_default_trait() {
        let env1 = SimulatorEnv::default();
        let env2 = SimulatorEnv::new();

        // Both should have the same defaults
        assert_eq!(env1.var("PORT").unwrap(), env2.var("PORT").unwrap());
    }

    #[test_log::test]
    #[serial]
    fn test_global_var() {
        // This tests the global PROVIDER functions
        // Ensure the variable doesn't exist from a previous test
        remove_var("GLOBAL_TEST");
        set_var("GLOBAL_TEST", "global_value");
        assert_eq!(var("GLOBAL_TEST").unwrap(), "global_value");
        remove_var("GLOBAL_TEST");
    }

    #[test_log::test]
    #[serial]
    fn test_global_var_or() {
        remove_var("MISSING_GLOBAL");
        assert_eq!(var_or("MISSING_GLOBAL", "fallback"), "fallback");
    }

    #[test_log::test]
    #[serial]
    fn test_global_var_parse() {
        set_var("GLOBAL_NUMBER", "777");
        let result: i32 = var_parse("GLOBAL_NUMBER").unwrap();
        assert_eq!(result, 777);
        remove_var("GLOBAL_NUMBER");
    }

    #[test_log::test]
    #[serial]
    fn test_global_var_parse_or() {
        remove_var("MISSING_NUMBER");
        let result: i32 = var_parse_or("MISSING_NUMBER", 999);
        assert_eq!(result, 999);
    }

    #[test_log::test]
    #[serial]
    fn test_global_var_parse_opt() {
        set_var("OPTIONAL_NUMBER", "555");
        let result: Option<i32> = var_parse_opt("OPTIONAL_NUMBER").unwrap();
        assert_eq!(result, Some(555));
        remove_var("OPTIONAL_NUMBER");
    }

    #[test_log::test]
    #[serial]
    fn test_global_var_exists() {
        // Ensure clean state
        remove_var("EXISTS_GLOBAL");
        assert!(!var_exists("EXISTS_GLOBAL"));

        set_var("EXISTS_GLOBAL", "yes");
        assert!(var_exists("EXISTS_GLOBAL"));
        remove_var("EXISTS_GLOBAL");
        assert!(!var_exists("EXISTS_GLOBAL"));
    }

    #[test_log::test]
    #[serial]
    fn test_global_vars() {
        clear();
        set_var("VARS_TEST1", "val1");
        set_var("VARS_TEST2", "val2");

        let all_vars = vars();
        assert!(all_vars.contains_key("VARS_TEST1"));
        assert!(all_vars.contains_key("VARS_TEST2"));

        reset();
    }

    #[test_log::test]
    #[serial]
    fn test_global_clear() {
        set_var("TO_BE_CLEARED", "value");
        clear();
        assert!(!var_exists("TO_BE_CLEARED"));
        reset(); // Restore defaults for other tests
    }

    #[test_log::test]
    #[serial]
    fn test_global_reset() {
        set_var("TO_BE_RESET", "custom");
        reset();
        assert!(!var_exists("TO_BE_RESET"));
        // Defaults should be restored
        assert!(var_exists("PORT"));
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_defaults_completeness() {
        let env = SimulatorEnv::new();

        // Test all documented defaults exist
        assert!(env.var_exists("SIMULATOR_SEED"));
        assert!(env.var_exists("SIMULATOR_UUID_SEED"));
        assert!(env.var_exists("SIMULATOR_EPOCH_OFFSET"));
        assert!(env.var_exists("SIMULATOR_STEP_MULTIPLIER"));
        assert!(env.var_exists("SIMULATOR_RUNS"));
        assert!(env.var_exists("SIMULATOR_MAX_PARALLEL"));
        assert!(env.var_exists("SIMULATOR_DURATION"));
        assert!(env.var_exists("DATABASE_URL"));
        assert!(env.var_exists("DB_HOST"));
        assert!(env.var_exists("DB_NAME"));
        assert!(env.var_exists("DB_USER"));
        assert!(env.var_exists("DB_PASSWORD"));
        assert!(env.var_exists("PORT"));
        assert!(env.var_exists("SSL_PORT"));
        assert!(env.var_exists("DEBUG_RENDERER"));
        assert!(env.var_exists("TOKIO_CONSOLE"));
    }

    #[test_log::test]
    #[serial]
    fn test_parse_various_types() {
        let env = SimulatorEnv::new();

        // Test bool
        env.set_var("BOOL_TRUE", "true");
        env.set_var("BOOL_FALSE", "false");
        assert!(env.var_parse::<bool>("BOOL_TRUE").unwrap());
        assert!(!env.var_parse::<bool>("BOOL_FALSE").unwrap());

        // Test float
        env.set_var("FLOAT", "2.5");
        assert!((env.var_parse::<f64>("FLOAT").unwrap() - 2.5).abs() < 0.001);

        // Test unsigned
        env.set_var("UNSIGNED", "42");
        assert_eq!(env.var_parse::<u32>("UNSIGNED").unwrap(), 42);
    }

    #[test_log::test]
    #[serial]
    fn test_simulator_env_arc_sharing() {
        // SimulatorEnv uses Arc<RwLock<...>> internally, so cloned instances share state
        let env1 = SimulatorEnv::new();
        let vars_clone = env1.vars.clone();
        let env2 = SimulatorEnv {
            vars: vars_clone,
            base: host_vars,
        };

        // Set a variable through env1
        env1.set_var("SHARED_VAR", "from_env1");

        // It should be visible through env2 since they share the same Arc
        assert_eq!(env2.var("SHARED_VAR").unwrap(), "from_env1");

        // Modify through env2
        env2.set_var("SHARED_VAR", "from_env2");

        // Change should be visible through env1
        assert_eq!(env1.var("SHARED_VAR").unwrap(), "from_env2");
    }

    #[test_log::test]
    #[serial]
    fn test_remove_nonexistent_var() {
        let env = SimulatorEnv::new();

        // Removing a non-existent variable should not panic
        env.remove_var("DEFINITELY_DOES_NOT_EXIST_123456789");

        // Environment should still work normally after
        assert_eq!(env.var("PORT").unwrap(), "8080");
    }

    #[test_log::test]
    #[serial]
    fn test_empty_string_value() {
        let env = SimulatorEnv::new();
        env.set_var("EMPTY_VAR", "");

        // Reading an empty string should succeed
        assert_eq!(env.var("EMPTY_VAR").unwrap(), "");

        // Empty string exists
        assert!(env.var_exists("EMPTY_VAR"));

        // Parsing empty string as String should work
        let s: String = env.var_parse("EMPTY_VAR").unwrap();
        assert_eq!(s, "");

        // Parsing empty string as number should fail with parse error
        let result: Result<i32> = env.var_parse("EMPTY_VAR");
        assert!(matches!(result, Err(EnvError::ParseError(_, _))));
    }

    #[test_log::test]
    #[serial]
    fn test_concurrent_read_write() {
        {
            use std::sync::Arc;
            use std::thread;

            let env = SimulatorEnv::new();
            let vars = Arc::clone(&env.vars);

            // Spawn multiple reader threads
            let mut handles = vec![];
            for i in 0..4 {
                let vars_clone = vars.clone();
                let handle = thread::spawn(move || {
                    let env = SimulatorEnv {
                        vars: vars_clone,
                        base: host_vars,
                    };
                    for _ in 0..100 {
                        // Read operations
                        let _ = env.var("PORT");
                        let _ = env.vars();
                        let _ = env.var_exists("SIMULATOR_SEED");
                    }
                    i
                });
                handles.push(handle);
            }

            // Spawn a writer thread
            let vars_clone = vars.clone();
            let writer = thread::spawn(move || {
                let env = SimulatorEnv {
                    vars: vars_clone,
                    base: host_vars,
                };
                for j in 0..100 {
                    env.set_var("CONCURRENT_VAR", &format!("value_{j}"));
                }
            });

            // All threads should complete without panicking (no deadlock, no data race)
            for handle in handles {
                handle.join().expect("Reader thread panicked");
            }
            writer.join().expect("Writer thread panicked");

            // Final state should be consistent
            let env = SimulatorEnv {
                vars,
                base: host_vars,
            };
            assert!(env.var("CONCURRENT_VAR").is_ok());
        }
    }

    #[test_log::test]
    #[serial]
    fn test_real_env_vars_preserved_on_new() {
        // Set a real env var before creating SimulatorEnv
        unsafe {
            std::env::set_var("REAL_TEST_VAR_FOR_SIMULATOR", "real_value");
        }

        let env = SimulatorEnv::new();

        // The real env var should be present
        assert_eq!(
            env.var("REAL_TEST_VAR_FOR_SIMULATOR").unwrap(),
            "real_value"
        );

        // Cleanup
        unsafe {
            std::env::remove_var("REAL_TEST_VAR_FOR_SIMULATOR");
        }
    }

    #[test_log::test]
    #[serial]
    fn test_reset_reloads_real_env_vars() {
        // Set up: ensure a real env var exists
        unsafe {
            std::env::set_var("REAL_VAR_FOR_RESET_TEST", "original");
        }

        let env = SimulatorEnv::new();
        assert_eq!(env.var("REAL_VAR_FOR_RESET_TEST").unwrap(), "original");

        // Clear the simulator env
        env.clear();
        assert!(env.var("REAL_VAR_FOR_RESET_TEST").is_err());

        // Change the real env var
        unsafe {
            std::env::set_var("REAL_VAR_FOR_RESET_TEST", "changed");
        }

        // Reset should reload from the real environment
        env.reset();
        assert_eq!(env.var("REAL_VAR_FOR_RESET_TEST").unwrap(), "changed");

        // Cleanup
        unsafe {
            std::env::remove_var("REAL_VAR_FOR_RESET_TEST");
        }
    }

    #[test_log::test]
    fn isolated_runs_see_only_their_own_variables() {
        let first = switchy_simulation::Context::new(1);
        let second = switchy_simulation::Context::new(2);
        switchy_simulation::with_context(Arc::clone(&first), || {
            assert!(!is_isolated());
            isolate([("SHELL".to_string(), "/bin/sim".to_string())]);
            assert!(is_isolated());
            assert_eq!(var("SHELL").unwrap(), "/bin/sim");
            assert!(var("PATH").is_err());
            set_var("ONLY_FIRST", "1");
            assert_eq!(var_os("ONLY_FIRST"), Some("1".into()));
            assert_eq!(vars().len(), 2);
        });
        switchy_simulation::with_context(second, || {
            assert!(!is_isolated());
            assert!(var("ONLY_FIRST").is_err());
        });
        switchy_simulation::with_context(first, || {
            assert_eq!(var("ONLY_FIRST").unwrap(), "1");
        });
    }

    #[test_log::test]
    #[serial]
    fn runs_are_sealed_from_the_hosts_environment() {
        // SAFETY: serial; no other thread of this test reads the environment meanwhile.
        unsafe {
            std::env::set_var("SWITCHY_ENV_SEALED_HOST", "host");
            std::env::set_var("SWITCHY_ENV_SEALED_PASSED", "passed");
            std::env::set_var("SIMULATOR_SEALED_KNOB", "knob");
        }
        pass_through(["SWITCHY_ENV_SEALED_PASSED"]);
        let run = switchy_simulation::Context::new(1);
        run.begin_run();
        switchy_simulation::with_context(Arc::clone(&run), || {
            assert!(
                var("SWITCHY_ENV_SEALED_HOST").is_err(),
                "a run cannot read the host"
            );
            assert_eq!(var("SWITCHY_ENV_SEALED_PASSED").unwrap(), "passed");
            assert_eq!(var("SIMULATOR_SEALED_KNOB").unwrap(), "knob");
            assert_eq!(var("PORT").unwrap(), "8080", "the defaults are there");
            set_var("SWITCHY_ENV_SEALED_WRITTEN", "run");
            reset();
            assert!(var("SWITCHY_ENV_SEALED_WRITTEN").is_err());
            assert!(
                var("SWITCHY_ENV_SEALED_HOST").is_err(),
                "a reset stays sealed"
            );
            set_var("SWITCHY_ENV_SEALED_WRITTEN", "run");
        });
        let other = switchy_simulation::Context::new(2);
        other.begin_run();
        switchy_simulation::with_context(other, || {
            assert!(
                var("SWITCHY_ENV_SEALED_WRITTEN").is_err(),
                "runs are separate"
            );
        });
        // Outside a run, the host's environment.
        std::thread::spawn(|| {
            assert!(var("SWITCHY_ENV_SEALED_WRITTEN").is_err());
            // The process-wide environment read the host before this test set its variable.
            reset();
            assert_eq!(var("SWITCHY_ENV_SEALED_HOST").unwrap(), "host");
        })
        .join()
        .unwrap();
        unsafe {
            std::env::remove_var("SWITCHY_ENV_SEALED_HOST");
            std::env::remove_var("SWITCHY_ENV_SEALED_PASSED");
            std::env::remove_var("SIMULATOR_SEALED_KNOB");
        }
    }
}
