//! `negi update`: the newest release in place of this binary, and the server restarted on it.

use std::path::{Path, PathBuf};

use tokio::process::Command;

const RELEASES: &str = "https://github.com/rifuki/negi/releases/latest";

/// How this binary was installed, which decides who updates it.
#[derive(Debug, PartialEq, Eq)]
pub enum Source {
    /// By install.sh, into `<prefix>/bin`: negi updates itself.
    Script { prefix: PathBuf },
    /// By a package manager, which would not know about a binary swapped under it.
    Managed { command: &'static str },
}

pub fn source(exe: &Path) -> Source {
    let path = exe.to_string_lossy();
    if path.contains("/Cellar/") || path.contains("/homebrew/") || path.contains("/linuxbrew/") {
        Source::Managed { command: "brew upgrade negi" }
    } else if path.contains("/node_modules/") {
        Source::Managed { command: "npm install -g @rifuki/negi" }
    } else if path.contains("/.cargo/bin/") {
        Source::Managed { command: "cargo install negi" }
    } else {
        let prefix = exe.parent().and_then(Path::parent).map(Path::to_path_buf).unwrap_or_default();
        Source::Script { prefix }
    }
}

/// "0.2.37" as numbers, so 0.2.10 sorts after 0.2.9.
pub fn version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.trim().trim_start_matches('v').split('.').map(|p| p.parse().ok());
    let v = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(v)
}

async fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program).args(args).output().await.map_err(|e| format!("{program}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if err.is_empty() { format!("{program} failed") } else { err });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The newest release's version: GitHub's /releases/latest redirects to its tag.
pub async fn latest() -> Result<String, String> {
    let url = run("curl", &["-fsSLI", "-o", "/dev/null", "-w", "%{url_effective}", RELEASES]).await?;
    let tag = url.rsplit("/tag/").next().filter(|_| url.contains("/tag/")).ok_or("GitHub named no release")?;
    let tag = tag.trim().trim_start_matches('v').to_owned();
    version(&tag).ok_or_else(|| format!("GitHub named an odd release: {tag}"))?;
    Ok(tag)
}

/// Runs the install script of release `to` into `prefix`. The script is that release's own,
/// read whole into a file before it runs, so a cut download never runs half a script; it
/// checks the tarball's checksum and, on a Mac, signs negi so its grants carry over.
pub async fn install(to: &str, prefix: &Path) -> Result<String, String> {
    let dir = std::env::temp_dir().join(format!("negi-update-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let script = dir.join("install.sh");
    let url = format!("https://raw.githubusercontent.com/rifuki/negi/v{to}/scripts/install.sh");
    let fetched = run("curl", &["-fsSL", "-o", &script.to_string_lossy(), &url]).await;
    let result = match fetched {
        Ok(_) => {
            let out = Command::new("sh")
                .arg(&script)
                .env("NEGI_VERSION", to)
                .env("NEGI_PREFIX", prefix)
                .output()
                .await
                .map_err(|e| e.to_string())?;
            let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            if out.status.success() { Ok(text.trim().to_owned()) } else { Err(text.trim().to_owned()) }
        }
        Err(e) => Err(e),
    };
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Restarts whatever keeps `negi serve` running: a launchd job on a Mac, a systemd user unit
/// on Linux, found by name. Returns the ones restarted; none means nobody runs it as a service.
pub async fn restart() -> Vec<String> {
    let mut done = Vec::new();
    if cfg!(target_os = "macos") {
        let uid = run("id", &["-u"]).await.unwrap_or_default().trim().to_owned();
        let list = run("launchctl", &["list"]).await.unwrap_or_default();
        for label in services(&list, |line| line.split_whitespace().nth(2)) {
            if run("launchctl", &["kickstart", "-k", &format!("gui/{uid}/{label}")]).await.is_ok() {
                done.push(label);
            }
        }
    } else {
        let list = run("systemctl", &["--user", "list-units", "--type=service", "--state=running", "--plain", "--no-legend"])
            .await
            .unwrap_or_default();
        for unit in services(&list, |line| line.split_whitespace().next()) {
            if run("systemctl", &["--user", "restart", &unit]).await.is_ok() {
                done.push(unit);
            }
        }
    }
    done
}

/// The names in a service listing that are negi's.
fn services<'a>(list: &'a str, name: impl Fn(&'a str) -> Option<&'a str>) -> Vec<String> {
    list.lines().filter_map(name).filter(|n| n.to_lowercase().contains("negi")).map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_numbers() {
        assert!(version("0.2.10") > version("0.2.9"));
        assert_eq!(version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(version("1.2"), None);
        assert_eq!(version("1.2.3.4"), None);
    }

    #[test]
    fn a_package_manager_keeps_its_own_install() {
        assert_eq!(source(Path::new("/opt/homebrew/Cellar/negi/0.2.37/bin/negi")), Source::Managed { command: "brew upgrade negi" });
        assert_eq!(source(Path::new("/usr/lib/node_modules/@rifuki/negi/bin/negi")), Source::Managed { command: "npm install -g @rifuki/negi" });
        assert_eq!(source(Path::new("/home/me/.cargo/bin/negi")), Source::Managed { command: "cargo install negi" });
        assert_eq!(source(Path::new("/home/me/.local/bin/negi")), Source::Script { prefix: "/home/me/.local".into() });
    }

    // Downloads a real release: run by hand with `--ignored`.
    #[tokio::test]
    #[ignore]
    async fn the_newest_release_installs_into_a_prefix() {
        let prefix = std::env::temp_dir().join(format!("negi-update-test-{}", std::process::id()));
        let newest = latest().await.unwrap();
        let said = install(&newest, &prefix).await.unwrap();
        assert!(said.contains(&format!("installed negi {newest}")), "{said}");
        let out = std::process::Command::new(prefix.join("bin/negi")).arg("--version").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), format!("negi {newest}"));
        std::fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn services_are_found_by_name() {
        let launchd = "PID\tStatus\tLabel\n3251\t0\tdev.negi.serve\n88\t0\tcom.apple.Finder\n-\t0\thomebrew.mxcl.negi\n";
        assert_eq!(services(launchd, |l| l.split_whitespace().nth(2)), ["dev.negi.serve", "homebrew.mxcl.negi"]);
        let systemd = "negi.service loaded active running negi: tmux on your phone\ndbus.service loaded active running D-Bus\n";
        assert_eq!(services(systemd, |l| l.split_whitespace().next()), ["negi.service"]);
    }
}
