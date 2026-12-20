//! Lets any program write `ssh <name>`: one small file per live connection in
//! `~/.ssh/varco/`, and a single `Include` line in the user's own config.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};

const INCLUDE: &str = "Include varco/*.conf";
const BACKUP: &str = "config.before-varco";

#[derive(Clone)]
pub struct SshFiles {
    ssh: PathBuf,
}

/// Removed from `~/.ssh` when dropped.
pub struct Entry {
    pub name: String,
    files: [PathBuf; 2],
}

impl Drop for Entry {
    fn drop(&mut self) {
        for file in &self.files {
            let _ = fs::remove_file(file);
        }
    }
}

impl SshFiles {
    pub fn new(home: &Path) -> Self {
        Self {
            ssh: home.join(".ssh"),
        }
    }

    fn folder(&self) -> PathBuf {
        self.ssh.join("varco")
    }

    fn config(&self) -> PathBuf {
        self.ssh.join("config")
    }

    /// Whether the user's config already has the line, so that they are told before it changes.
    pub fn is_included(&self) -> bool {
        fs::read(self.config()).is_ok_and(|config| {
            String::from_utf8_lossy(&config)
                .lines()
                .any(|line| line.trim() == INCLUDE)
        })
    }

    /// Adds the line on top: further down it would belong to the last `Host` block.
    pub fn include(&self) -> Result<()> {
        if self.is_included() {
            return Ok(());
        }
        private_dir(&self.ssh)?;
        let path = self.config();
        let mut config = format!("{INCLUDE}\n").into_bytes();
        match fs::read(&path) {
            Ok(former) => {
                let kept = |path: &PathBuf| fs::read(path).is_ok_and(|kept| kept == former);
                let mut backups = std::iter::once(self.ssh.join(BACKUP))
                    .chain((2..).map(|n| self.ssh.join(format!("{BACKUP}-{n}"))));
                let backup = backups.find(|path| !path.exists() || kept(path));
                let backup = backup.expect("an endless supply of names");
                if !backup.exists() {
                    private_file(&backup, &former)?;
                }
                config.push(b'\n');
                config.extend(former);
                // In place: the config may be a link, and its permissions are the user's.
                fs::write(&path, config).with_context(|| path.display().to_string())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => private_file(&path, &config),
            Err(e) => Err(e).with_context(|| path.display().to_string()),
        }
    }

    pub fn register(&self, pc: &str, port: u16, host_key: &str, key: &Path) -> Result<Entry> {
        self.clean();
        let folder = self.folder();
        private_dir(&self.ssh)?;
        private_dir(&folder)?;
        let base = slug(pc);
        let taken = self.user_hosts();
        let name = std::iter::once(base.clone())
            .chain((2..).map(|n| format!("{base}-{n}")))
            .find(|name| !taken.contains(name) && !folder.join(format!("{name}.conf")).exists())
            .expect("an endless supply of names");
        let files = [
            folder.join(format!("{name}.conf")),
            folder.join(format!("{name}.hosts")),
        ];
        private_file(
            &files[1],
            format!("[127.0.0.1]:{port} {host_key}\n").as_bytes(),
        )?;
        // The last lines shield the connection from what a `Host *` of the user may set.
        let block = format!(
            "Host {name}\n  HostName 127.0.0.1\n  Port {port}\n  User varco\n  \
             IdentityFile {}\n  IdentitiesOnly yes\n  IdentityAgent none\n  \
             UserKnownHostsFile {}\n  StrictHostKeyChecking yes\n  HostKeyAlgorithms ssh-ed25519\n  \
             PreferredAuthentications publickey\n  ControlPath none\n  ProxyCommand none\n  \
             ForwardAgent no\n  ForwardX11 no\n  ClearAllForwardings yes\n  \
             PubkeyAuthentication yes\n  HostKeyAlias [127.0.0.1]:{port}\n  \
             RemoteCommand none\n  RequestTTY auto\n",
            quoted(key),
            quoted(&files[1]),
        );
        private_file(&files[0], block.as_bytes())?;
        Ok(Entry { name, files })
    }

    /// Removes what a crash left: an entry whose port no longer answers.
    pub fn clean(&self) {
        let Ok(files) = fs::read_dir(self.folder()) else {
            return;
        };
        for path in files.flatten().map(|file| file.path()) {
            if path.extension().is_none_or(|kind| kind != "conf") {
                continue;
            }
            let port = fs::read_to_string(&path).ok().and_then(|text| {
                let line = text.lines().find_map(|l| l.trim().strip_prefix("Port "))?;
                line.parse::<u16>().ok()
            });
            let alive = port.is_some_and(|port| {
                let address = SocketAddr::from(([127, 0, 0, 1], port));
                TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok()
            });
            if !alive {
                let _ = fs::remove_file(path.with_extension("hosts"));
                let _ = fs::remove_file(path);
            }
        }
    }

    /// On Windows a port that no longer answers takes the whole timeout to say so.
    pub fn clean_in_background(&self) -> std::thread::JoinHandle<()> {
        let files = self.clone();
        std::thread::spawn(move || files.clean())
    }

    fn user_hosts(&self) -> Vec<String> {
        let mut hosts = Vec::new();
        let mut read = HashSet::new();
        let mut files = vec![self.config()];
        while let Some(file) = files.pop() {
            if !read.insert(file.clone()) {
                continue;
            }
            let config = fs::read(&file).unwrap_or_default();
            for line in String::from_utf8_lossy(&config).lines() {
                let mut words = words(line).into_iter();
                let word = words.next().unwrap_or_default().to_lowercase();
                match word.as_str() {
                    "host" => hosts.extend(words.map(|name| name.to_lowercase())),
                    "include" => files.extend(words.flat_map(|path| self.included(&path))),
                    _ => {}
                }
            }
        }
        hosts
    }

    fn included(&self, path: &str) -> Vec<PathBuf> {
        let home = self.ssh.parent().unwrap_or(&self.ssh);
        let (base, path) = match path.strip_prefix("~/") {
            Some(path) => (home, path),
            None => (self.ssh.as_path(), path),
        };
        // The folder itself may hold characters a pattern gives a meaning to.
        let pattern = match Path::new(path).is_absolute() {
            true => path.to_owned(),
            false => format!("{}/{path}", glob::Pattern::escape(&base.to_string_lossy())),
        };
        let options = glob::MatchOptions {
            case_sensitive: true,
            require_literal_separator: true,
            require_literal_leading_dot: true,
        };
        glob::glob_with(&pattern, options).map_or_else(|_| Vec::new(), |f| f.flatten().collect())
    }
}

/// The words of a config line: `Word value "other value"`, or `Word=value`.
fn words(line: &str) -> Vec<String> {
    let line = line.trim();
    let end = line
        .find(|c: char| c.is_whitespace() || c == '=')
        .unwrap_or(line.len());
    let (word, rest) = line.split_at(end);
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest);
    let mut words = vec![word.to_owned()];
    for (i, part) in rest.split('"').enumerate() {
        match i % 2 {
            0 => words.extend(part.split_whitespace().map(Into::into)),
            _ => words.push(part.to_owned()),
        }
    }
    words
}

/// `ssh` reads a backslash as an escape, and accepts slashes on Windows too.
fn quoted(path: &Path) -> String {
    let path = path.display().to_string();
    let path = if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path
    };
    format!("\"{}\"", path.replace('%', "%%"))
}

fn slug(pc: &str) -> String {
    let name: String = pc
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect();
    match name.split_whitespace().collect::<Vec<_>>().join("-") {
        name if name.is_empty() => "pc".into(),
        name => name,
    }
}

fn private_dir(path: &Path) -> Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(path)
        .with_context(|| path.display().to_string())
}

fn private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .with_context(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const HOST_KEY: &str = "ssh-ed25519 AAAA";

    struct Home {
        dir: tempfile::TempDir,
        files: SshFiles,
        live: TcpListener,
    }

    impl Home {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let files = SshFiles::new(dir.path());
            let live = TcpListener::bind("127.0.0.1:0").unwrap();
            Self { dir, files, live }
        }

        fn with_config(text: &str) -> Self {
            let home = Self::new();
            fs::create_dir(home.ssh()).unwrap();
            fs::write(home.ssh().join("config"), text).unwrap();
            home
        }

        fn ssh(&self) -> PathBuf {
            self.dir.path().join(".ssh")
        }

        fn config(&self) -> String {
            fs::read_to_string(self.ssh().join("config")).unwrap()
        }

        fn port(&self) -> u16 {
            self.live.local_addr().unwrap().port()
        }

        fn register(&self, pc: &str) -> Entry {
            let key = self.dir.path().join("my key");
            self.files
                .register(pc, self.port(), HOST_KEY, &key)
                .unwrap()
        }
    }

    #[test]
    fn the_line_is_added_once_on_top_and_the_rest_is_kept() {
        let former = "Host box\n  Port 22";
        let home = Home::with_config(former);
        assert!(!home.files.is_included());
        home.files.include().unwrap();
        home.files.include().unwrap();
        assert!(home.files.is_included());
        assert_eq!(home.config(), format!("{INCLUDE}\n\n{former}"));
        let backup = fs::read_to_string(home.ssh().join(BACKUP)).unwrap();
        assert_eq!(backup, former);

        // The line was removed by hand, and the rest has changed since.
        let later = "Host box\n  Port 23";
        fs::write(home.ssh().join("config"), later).unwrap();
        home.files.include().unwrap();
        let second = fs::read_to_string(home.ssh().join(format!("{BACKUP}-2"))).unwrap();
        assert_eq!(second, later);
    }

    #[test]
    fn a_missing_config_is_created() {
        let home = Home::new();
        home.files.include().unwrap();
        assert_eq!(home.config(), format!("{INCLUDE}\n"));
        assert!(!home.ssh().join(BACKUP).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_config_stays_a_link() {
        let home = Home::new();
        fs::create_dir(home.ssh()).unwrap();
        let real = home.dir.path().join("dotfiles");
        fs::write(&real, "Host box\n").unwrap();
        std::os::unix::fs::symlink(&real, home.ssh().join("config")).unwrap();
        home.files.include().unwrap();
        assert!(home.ssh().join("config").is_symlink());
        assert!(fs::read_to_string(real).unwrap().starts_with(INCLUDE));
    }

    #[test]
    fn names_are_usable_and_never_shadow_another() {
        let home = Home::with_config("Host  office-srv other\nhost=Lab\n");
        assert_eq!(home.register("Bürö PC").name, "b-r-pc");
        assert_eq!(home.register("").name, "pc");
        assert_eq!(home.register("OFFICE-SRV").name, "office-srv-2");
        assert_eq!(home.register("lab").name, "lab-2");
        let first = home.register("Alex");
        let second = home.register("alex");
        assert_eq!((&*first.name, &*second.name), ("alex", "alex-2"));
        drop((first, second));
        let left = fs::read_dir(home.files.folder()).unwrap().count();
        assert_eq!(left, 0);
    }

    #[test]
    fn names_in_included_files_are_taken_too() {
        let home = Home::with_config("Include work/*.conf \"my hosts\"\nInclude ~/else\n");
        let write = |path: PathBuf, text: String| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let absolute = home.dir.path().join("absolute");
        let include = format!("Host office\ninclude={}\n", quoted(&absolute));
        write(home.ssh().join("work/a.conf"), include);
        write(home.ssh().join("work/ignored.txt"), "Host free\n".into());
        write(home.ssh().join("my hosts"), "Host lab\n".into());
        write(home.dir.path().join("else"), "Host shop\n".into());
        // Includes itself.
        let again = format!("Host store\nInclude {}\n", quoted(&absolute));
        write(absolute, again);
        for taken in ["office", "lab", "shop", "store"] {
            assert_eq!(home.register(taken).name, format!("{taken}-2"));
        }
        assert_eq!(home.register("free").name, "free");
    }

    #[test]
    fn what_a_crash_left_is_removed() {
        let home = Home::new();
        let alive = home.register("alive");
        let key = home.dir.path().join("key");
        let crashed = home.files.register("crashed", 1, HOST_KEY, &key);
        std::mem::forget(crashed.unwrap());
        home.files.clean();
        assert!(home.files.folder().join("alive.conf").exists());
        assert!(!home.files.folder().join("crashed.conf").exists());
        assert!(!home.files.folder().join("crashed.hosts").exists());
        drop(alive);
    }

    #[test]
    fn the_background_clean_leaves_the_same() {
        let home = Home::new();
        let alive = home.register("alive");
        let key = home.dir.path().join("key");
        let crashed = home.files.register("crashed", 1, HOST_KEY, &key);
        std::mem::forget(crashed.unwrap());
        home.files.clean_in_background().join().unwrap();
        assert!(home.files.folder().join("alive.conf").exists());
        assert!(!home.files.folder().join("crashed.conf").exists());
        assert!(!home.files.folder().join("crashed.hosts").exists());
        drop(alive);
    }

    #[test]
    fn ssh_understands_the_entry() {
        let home = Home::with_config(
            "Host *\n  ProxyJump bastion\n  User someone\n  RemoteCommand top\n  \
             RequestTTY force\n  LocalForward 8080 x:80\n  PubkeyAuthentication no\n  \
             HostKeyAlias other\n",
        );
        let entry = home.register("office");
        // `Include` looks in the real home: the same reading order, in one file.
        let mut both = fs::read(home.files.folder().join("office.conf")).unwrap();
        both.extend(home.config().into_bytes());
        let config = home.dir.path().join("both");
        fs::write(&config, both).unwrap();
        let out = std::process::Command::new("ssh")
            .args(["-G", "-F"])
            .arg(config)
            .arg(&entry.name)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
        for wanted in [
            "hostname 127.0.0.1".to_owned(),
            format!("port {}", home.port()),
            "stricthostkeychecking true".into(),
            "identitiesonly yes".into(),
            "my key".into(),
            "user varco".into(),
            "requesttty auto".into(),
            "pubkeyauthentication true".into(),
            format!("hostkeyalias [127.0.0.1]:{}", home.port()),
        ] {
            assert!(text.contains(&wanted), "{wanted}\n{text}");
        }
        for unwanted in ["bastion", "remotecommand top", "localforward"] {
            assert!(!text.contains(unwanted), "{unwanted}\n{text}");
        }
    }
}
