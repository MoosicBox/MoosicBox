//! systemd unit, sysusers.d and tmpfiles.d files of service products.
//!
//! Linux packages and the AUR package install these so a service runs as
//! its own system user with a private state directory:
//!
//! * `/usr/lib/systemd/system/<id>.service`
//! * `/usr/lib/sysusers.d/<id>.conf`
//! * `/usr/lib/tmpfiles.d/<id>.conf`
//!
//! Packages never enable or start the service; administrators do.

use std::fmt::Write as _;

use crate::dist::plan::Release;

/// The installed path of the systemd unit of `release`.
#[must_use]
pub fn unit_path(release: &Release) -> String {
    format!("/usr/lib/systemd/system/{}.service", release.plan.product)
}

/// The installed path of the sysusers.d file of `release`.
#[must_use]
pub fn sysusers_path(release: &Release) -> String {
    format!("/usr/lib/sysusers.d/{}.conf", release.plan.product)
}

/// The installed path of the tmpfiles.d file of `release`.
#[must_use]
pub fn tmpfiles_path(release: &Release) -> String {
    format!("/usr/lib/tmpfiles.d/{}.conf", release.plan.product)
}

/// Substitutes `{state_dir}` in a configured value.
#[must_use]
pub fn expand(release: &Release, value: &str) -> String {
    value.replace(
        crate::dist::config::STATE_DIR_PLACEHOLDER,
        &release.product().service_state_dir(),
    )
}

/// Quotes one `ExecStart=` word for systemd when it needs it.
fn systemd_word(word: &str) -> String {
    if !word.is_empty() && !word.contains(|c: char| c.is_whitespace() || "\"'\\;$%".contains(c)) {
        return word.to_string();
    }
    let escaped = word
        .replace('\\', r"\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{escaped}\"")
}

/// The systemd unit of `release`, running its service executable from
/// `/usr/bin` as its own user with its state directory as the working
/// directory, and a hardened sandbox.
#[must_use]
pub fn systemd_unit(release: &Release) -> String {
    let product = release.product();
    let service = product.service.clone().unwrap_or_default();
    let user = product.service_user();
    let state_dir = product.service_state_dir();
    let description = service
        .description
        .as_deref()
        .unwrap_or(&release.plan.description);

    let mut exec = format!("/usr/bin/{}", product.service_bin());
    for arg in &service.args {
        exec.push(' ');
        exec.push_str(&systemd_word(&expand(release, arg)));
    }

    let mut unit = String::new();
    let _ = writeln!(unit, "[Unit]");
    let _ = writeln!(unit, "Description={description}");
    let _ = writeln!(unit, "Documentation={}", release.plan.homepage);
    let _ = writeln!(unit, "After=network-online.target");
    let _ = writeln!(unit, "Wants=network-online.target");
    let _ = writeln!(unit);
    let _ = writeln!(unit, "[Service]");
    let _ = writeln!(unit, "Type=simple");
    let _ = writeln!(unit, "User={user}");
    let _ = writeln!(unit, "Group={user}");
    let _ = writeln!(unit, "WorkingDirectory={state_dir}");
    let _ = writeln!(unit, "Environment=HOME={state_dir}");
    for (key, value) in &service.environment {
        let _ = writeln!(
            unit,
            "Environment={}",
            systemd_word(&format!("{key}={}", expand(release, value)))
        );
    }
    let _ = writeln!(unit, "ExecStart={exec}");
    let _ = writeln!(unit, "Restart=on-failure");
    let _ = writeln!(unit, "RestartSec=5");
    let _ = writeln!(unit, "NoNewPrivileges=yes");
    let _ = writeln!(unit, "PrivateTmp=yes");
    let _ = writeln!(unit, "ProtectSystem=strict");
    let _ = writeln!(unit, "ProtectHome=yes");
    let _ = writeln!(unit, "ReadWritePaths={state_dir}");
    let _ = writeln!(unit, "ProtectKernelTunables=yes");
    let _ = writeln!(unit, "ProtectKernelModules=yes");
    let _ = writeln!(unit, "ProtectControlGroups=yes");
    let _ = writeln!(unit, "RestrictSUIDSGID=yes");
    let _ = writeln!(unit, "LockPersonality=yes");
    let _ = writeln!(unit);
    let _ = writeln!(unit, "[Install]");
    let _ = writeln!(unit, "WantedBy=multi-user.target");
    unit
}

/// The sysusers.d file creating the service's system user and group.
#[must_use]
pub fn sysusers(release: &Release) -> String {
    let product = release.product();
    format!(
        "u {user} - \"{id} service\" {state_dir}\n",
        user = product.service_user(),
        id = product.id,
        state_dir = product.service_state_dir(),
    )
}

/// The tmpfiles.d file creating the service's private state directory.
#[must_use]
pub fn tmpfiles(release: &Release) -> String {
    let product = release.product();
    format!(
        "d {state_dir} 0750 {user} {user} -\n",
        user = product.service_user(),
        state_dir = product.service_state_dir(),
    )
}

/// Shell run after installing or upgrading the package: creates the user
/// and state directory and reloads systemd, without enabling the service.
#[must_use]
pub fn postinstall_script(release: &Release) -> String {
    format!(
        "#!/bin/sh\nset -e\n\
         if command -v systemd-sysusers >/dev/null 2>&1; then systemd-sysusers {sysusers} || true; fi\n\
         if command -v systemd-tmpfiles >/dev/null 2>&1; then systemd-tmpfiles --create {tmpfiles} || true; fi\n\
         if [ -d /run/systemd/system ]; then systemctl daemon-reload || true; fi\n",
        sysusers = sysusers_path(release),
        tmpfiles = tmpfiles_path(release),
    )
}

/// Shell run after removing the package: reloads systemd.
#[must_use]
pub fn postremove_script() -> String {
    "#!/bin/sh\nset -e\nif [ -d /run/systemd/system ]; then systemctl daemon-reload || true; fi\n"
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::fixtures::release;

    #[test]
    fn unit_runs_the_service_bin_as_its_user() {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let unit = systemd_unit(&release);
        assert!(
            unit.contains("ExecStart=/usr/bin/tool --port 8001\n"),
            "{unit}"
        );
        assert!(unit.contains("User=tool\n"));
        assert!(unit.contains("WorkingDirectory=/var/lib/tool\n"));
        assert!(
            unit.contains("Environment=TOOL_DATA=/var/lib/tool\n"),
            "{unit}"
        );
        assert!(unit.contains("ReadWritePaths=/var/lib/tool\n"));
        assert_eq!(
            sysusers(&release),
            "u tool - \"tool service\" /var/lib/tool\n"
        );
        assert_eq!(tmpfiles(&release), "d /var/lib/tool 0750 tool tool -\n");
        assert!(
            postinstall_script(&release).contains("systemd-sysusers /usr/lib/sysusers.d/tool.conf")
        );
    }

    #[test]
    fn exec_words_are_quoted_when_needed() {
        assert_eq!(systemd_word("plain"), "plain");
        assert_eq!(systemd_word("two words"), "\"two words\"");
        assert_eq!(systemd_word("100%"), "\"100%%\"");
        assert_eq!(systemd_word(""), "\"\"");
    }
}
