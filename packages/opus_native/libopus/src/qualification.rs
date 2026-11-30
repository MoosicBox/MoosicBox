//! Qualification rules shared by the build script and negative tests.

use std::fmt::Write as _;

/// Required public reference source revision.
pub const REVISION: &str = "34bba701ae97c913de719b1f7c10686f62cddb15";

/// Validates source identity and effective generated configuration.
///
/// # Errors
/// * Rejects a different revision, tracked modifications, or incompatible configuration.
pub fn qualify(revision: &str, clean: bool, config: &str, cache: &str) -> Result<(), String> {
    if revision != REVISION || !clean {
        return Err("reference source revision/cleanliness mismatch".into());
    }
    let defined = |name: &str| {
        config.lines().any(|line| {
            let mut words = line.split_whitespace();
            words.next() == Some("#define") && words.next() == Some(name)
        })
    };
    if !defined("FIXED_POINT")
        || defined("ENABLE_RES24")
        || defined("ENABLE_QEXT")
        || !defined("DISABLE_FLOAT_API")
    {
        return Err("reference requires fixed-point, no RES24/QEXT, no float API".into());
    }
    for expected in [
        "OPUS_FIXED_POINT:BOOL=ON",
        "OPUS_DISABLE_INTRINSICS:BOOL=ON",
        "OPUS_ENABLE_FLOAT_API:BOOL=OFF",
    ] {
        if !cache.lines().any(|line| line == expected) {
            return Err(format!("missing effective CMake setting: {expected}"));
        }
    }
    Ok(())
}

/// Validates effective compiler definitions as well as generated configuration.
///
/// # Errors
/// * Rejects missing required defines, overrides/undefines, or enabled SIMD/RES24/QEXT.
pub fn qualify_command(config: &str, cache: &str, command: &str) -> Result<String, String> {
    let mut effective = config.to_owned();
    for word in command.split_whitespace() {
        let word = word.trim_matches(['\'', '"']);
        if matches!(word, "-U" | "/U") || macro_flag(word, 'U').is_some() {
            return Err("compiler undefines are not qualified".into());
        }
        if let Some(definition) = macro_flag(word, 'D') {
            let (name, value) = definition.split_once('=').unwrap_or((definition, "1"));
            if (name == "FIXED_POINT" && value != "1")
                || name.starts_with("OPUS_X86_")
                || name.starts_with("OPUS_ARM_")
            {
                return Err(format!("unqualified compiler definition: {definition}"));
            }
            let _ = write!(effective, "\n#define {name} {value}\n");
        }
    }
    qualify(REVISION, true, &effective, cache)?;
    Ok(effective)
}

/// Returns the macro operand of a `-<flag>NAME[=VALUE]` or `/<flag>NAME[=VALUE]`
/// word, so absolute paths such as `/Users/...` or `/Data/...` are not flags.
fn macro_flag(word: &str, flag: char) -> Option<&str> {
    let operand = word
        .strip_prefix('-')
        .or_else(|| word.strip_prefix('/'))?
        .strip_prefix(flag)?
        .trim_matches(['\'', '"']);
    let name = operand.split_once('=').map_or(operand, |(name, _)| name);
    let mut chars = name.chars();
    let valid = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then_some(operand)
}

#[cfg(test)]
mod tests {
    use super::*;
    const CONFIG: &str = "#define FIXED_POINT 1\n#define DISABLE_FLOAT_API 1\n";
    const CACHE: &str = "OPUS_FIXED_POINT:BOOL=ON\nOPUS_DISABLE_INTRINSICS:BOOL=ON\nOPUS_ENABLE_FLOAT_API:BOOL=OFF\n";
    #[test]
    fn rejects_unqualified_reference() {
        assert!(qualify(REVISION, true, CONFIG, CACHE).is_ok());
        assert!(qualify("wrong", true, CONFIG, CACHE).is_err());
        assert!(qualify(REVISION, false, CONFIG, CACHE).is_err());
        for name in ["ENABLE_RES24", "ENABLE_QEXT"] {
            assert!(
                qualify(
                    REVISION,
                    true,
                    &format!("{CONFIG}#define {name} 1\n"),
                    CACHE
                )
                .is_err()
            );
        }
        assert!(
            qualify(
                REVISION,
                true,
                CONFIG,
                &CACHE.replace("INTRINSICS:BOOL=ON", "INTRINSICS:BOOL=OFF")
            )
            .is_err()
        );
        for command in [
            "-DFIXED_POINT=0 -DDISABLE_FLOAT_API",
            "-DFIXED_POINT=1 -DDISABLE_FLOAT_API -DENABLE_RES24",
            "-DFIXED_POINT=1 -DDISABLE_FLOAT_API -DENABLE_QEXT",
            "-DFIXED_POINT=1 -DDISABLE_FLOAT_API -UENABLE_RES24",
            "-DFIXED_POINT=1 -DDISABLE_FLOAT_API -DOPUS_X86_MAY_HAVE_SSE",
            "/DFIXED_POINT=1 /DDISABLE_FLOAT_API /UENABLE_RES24",
            "/DFIXED_POINT=1 /DDISABLE_FLOAT_API /U ENABLE_RES24",
            "-DFIXED_POINT=1 -DDISABLE_FLOAT_API '-UENABLE_RES24'",
        ] {
            assert!(qualify_command("", CACHE, command).is_err());
        }
        assert!(qualify_command("", CACHE, "cc -DFIXED_POINT=1 -DDISABLE_FLOAT_API").is_ok());
        // macOS runner paths start with /U and /D; they are not compiler flags.
        assert!(
            qualify_command(
                "",
                CACHE,
                "/usr/bin/cc -DFIXED_POINT=1 -DDISABLE_FLOAT_API -I/Users/runner/work/opus/include \
                 -o /Users/runner/out/bands.c.o -c /Data/opus/celt/bands.c"
            )
            .is_ok()
        );
        assert!(qualify(REVISION, true, "", CACHE).is_err());
    }
}
