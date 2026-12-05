//! Path conversion between WSL and Windows.
//!
//! WSL mounts each Windows drive under `/mnt/<drive letter>`, so the Windows
//! path `C:\Music` is `/mnt/c/Music` from inside WSL. Clients often send paths
//! in that form, and on Windows they have to be turned back into Windows paths
//! before they can be opened.

/// Converts a path to the form this computer uses.
///
/// On Windows the path goes through [`wsl_to_windows_path`], so
/// `/mnt/c/Music/song.flac` becomes `C:\Music\song.flac`. On every other
/// operating system the path is returned unchanged.
///
/// # Examples
///
/// ```
/// use moosicbox_os_interop::path::to_native_path;
///
/// let path = to_native_path("/mnt/d/Music/song.flac");
///
/// if cfg!(target_os = "windows") {
///     assert_eq!(path, "D:\\Music\\song.flac");
/// } else {
///     assert_eq!(path, "/mnt/d/Music/song.flac");
/// }
/// ```
#[must_use]
pub fn to_native_path(path: &str) -> String {
    if cfg!(target_os = "windows") {
        wsl_to_windows_path(path)
    } else {
        path.to_string()
    }
}

/// Converts a WSL path to a Windows path, whatever operating system this is.
///
/// A leading `/mnt/<drive letter>` becomes the upper-case drive (`/mnt/c`
/// becomes `C:\`), and every `/` becomes `\`. Only a single-letter mount at
/// the very start of the path counts as a drive, so `/mnt/data/song.flac` and
/// `/home/me/mnt/c/song.flac` keep their directories and only have their
/// separators changed.
///
/// # Examples
///
/// ```
/// use moosicbox_os_interop::path::wsl_to_windows_path;
///
/// assert_eq!(wsl_to_windows_path("/mnt/c/Users/me"), "C:\\Users\\me");
/// assert_eq!(wsl_to_windows_path("/mnt/e"), "E:\\");
/// assert_eq!(wsl_to_windows_path("/srv/music"), "\\srv\\music");
/// ```
#[must_use]
pub fn wsl_to_windows_path(path: &str) -> String {
    match split_wsl_drive(path) {
        Some((drive, rest)) => {
            let mut converted = String::with_capacity(rest.len() + 3);
            converted.push(drive.to_ascii_uppercase());
            converted.push(':');
            if rest.is_empty() {
                converted.push('\\');
            } else {
                converted.push_str(&rest.replace('/', "\\"));
            }
            converted
        }
        None => path.replace('/', "\\"),
    }
}

/// Splits `/mnt/<letter>[/rest]` into the drive letter and `/rest`.
fn split_wsl_drive(path: &str) -> Option<(char, &str)> {
    let after_mnt = path.strip_prefix("/mnt/")?;
    let mut chars = after_mnt.chars();
    let drive = chars.next().filter(char::is_ascii_alphabetic)?;
    let rest = chars.as_str();

    (rest.is_empty() || rest.starts_with('/')).then_some((drive, rest))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn converts_mounted_drive_to_drive_letter() {
        assert_eq!(
            wsl_to_windows_path("/mnt/c/Users/test/file.mp3"),
            "C:\\Users\\test\\file.mp3"
        );
    }

    #[test]
    fn upper_cases_the_drive_letter() {
        assert_eq!(
            wsl_to_windows_path("/mnt/d/data/music.flac"),
            "D:\\data\\music.flac"
        );
        assert_eq!(wsl_to_windows_path("/mnt/D/data"), "D:\\data");
    }

    #[test]
    fn converts_deep_paths() {
        assert_eq!(
            wsl_to_windows_path("/mnt/e/Music/Albums/2023/Best/track.flac"),
            "E:\\Music\\Albums\\2023\\Best\\track.flac"
        );
    }

    #[test]
    fn converts_drive_root() {
        assert_eq!(wsl_to_windows_path("/mnt/c"), "C:\\");
        assert_eq!(wsl_to_windows_path("/mnt/c/"), "C:\\");
    }

    #[test]
    fn only_changes_separators_without_a_mounted_drive() {
        assert_eq!(
            wsl_to_windows_path("/some/other/path.mp3"),
            "\\some\\other\\path.mp3"
        );
    }

    #[test]
    fn leaves_multi_letter_mounts_as_directories() {
        assert_eq!(
            wsl_to_windows_path("/mnt/data/song.flac"),
            "\\mnt\\data\\song.flac"
        );
    }

    #[test]
    fn ignores_mnt_in_the_middle_of_a_path() {
        assert_eq!(
            wsl_to_windows_path("/home/me/mnt/c/song.flac"),
            "\\home\\me\\mnt\\c\\song.flac"
        );
    }

    #[test]
    fn leaves_windows_paths_alone() {
        assert_eq!(wsl_to_windows_path("C:\\Users\\test"), "C:\\Users\\test");
    }

    #[test]
    fn ignores_non_letter_drives() {
        assert_eq!(wsl_to_windows_path("/mnt/1/song"), "\\mnt\\1\\song");
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn native_path_is_unchanged_off_windows() {
        let path = "/mnt/c/Users/test";
        assert_eq!(to_native_path(path), path);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn native_path_is_converted_on_windows() {
        assert_eq!(to_native_path("/mnt/c/Users/test"), "C:\\Users\\test");
    }
}
