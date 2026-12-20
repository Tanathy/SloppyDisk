//! SFTP and SCP over SSH (libssh2). The server's host key is remembered on the first
//! connect (in the encrypted vault) and a different one is refused. SCP has no
//! listing of its own: folders are read with `ls` over the same SSH connection.

use crate::pool::{Attrs, Change, Item, Session};
use crate::store::{Conn, Proto};
use crate::util::{err, from_unix, other, sh_quote};
use sc_api::{RStat, RemoteWriter};
use ssh2::{FileStat, OpenFlags, OpenType, RenameFlags, Sftp};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;

pub struct Ssh {
    sess: ssh2::Session,
    /// Listing and file management (SCP too, when the server has the subsystem).
    sftp: Option<Sftp>,
    /// SCP: transfers go over scp, not sftp.
    scp: bool,
}

fn se(e: ssh2::Error) -> io::Error {
    // SFTP status codes: 2 no such file, 3 permission denied, 11 file already exists.
    let kind = match e.code() {
        ssh2::ErrorCode::SFTP(2) => io::ErrorKind::NotFound,
        ssh2::ErrorCode::SFTP(3) => io::ErrorKind::PermissionDenied,
        ssh2::ErrorCode::SFTP(11) => io::ErrorKind::AlreadyExists,
        ssh2::ErrorCode::SFTP(8) => io::ErrorKind::Unsupported,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, e.message().to_string())
}

impl Ssh {
    pub fn connect(c: &Conn) -> io::Result<Self> {
        let mut last = other("no address");
        let mut tcp = None;
        for a in (c.host.trim(), c.port()).to_socket_addrs()? {
            match TcpStream::connect_timeout(&a, c.timeout()) {
                Ok(s) => {
                    tcp = Some(s);
                    break;
                }
                Err(e) => last = e,
            }
        }
        let tcp = tcp.ok_or(last)?;
        let mut sess = ssh2::Session::new().map_err(se)?;
        sess.set_tcp_stream(tcp);
        sess.set_timeout(c.timeout().as_millis() as u32);
        sess.set_compress(c.compress);
        if !c.kex.trim().is_empty() {
            // Only what the library has: an unknown name would refuse the whole list.
            let have = kex_algorithms();
            let want: Vec<&str> = c.kex.split(',').map(str::trim).filter(|k| have.iter().any(|h| h == k)).collect();
            if !want.is_empty() {
                sess.method_pref(ssh2::MethodType::Kex, &want.join(",")).map_err(se)?;
            }
        }
        sess.handshake().map_err(se)?;
        // Trust on first use, then only that key.
        let key = sess.host_key_hash(ssh2::HashType::Sha256).map(crate::util::hex).ok_or_else(|| other("no host key"))?;
        if c.host_key.is_empty() {
            crate::store::set_host_key(&c.name, &key)?;
        } else if c.host_key != key {
            return Err(err(io::ErrorKind::PermissionDenied, sc_api::trf("rm_host_key_changed", &[&c.host, &key])));
        }
        login(&sess, c, &c.user)?;
        if c.keepalive > 0 {
            sess.set_keepalive(true, c.keepalive);
        }
        let scp = c.proto == Proto::Scp;
        // SCP has no listing: SFTP when the server offers it, else `ls` over a shell.
        let sftp = match sess.sftp() {
            Ok(s) => Some(s),
            Err(_) if scp || c.scp_fallback => None,
            Err(e) => return Err(se(e)),
        };
        // A server without the SFTP subsystem: everything over SCP.
        let scp = scp || sftp.is_none();
        Ok(Ssh { sess, sftp, scp })
    }

    /// Runs a shell command; its stdout, or its stderr as the error.
    fn exec(&mut self, cmd: &str) -> io::Result<String> {
        let mut ch = self.sess.channel_session().map_err(se)?;
        ch.exec(cmd).map_err(se)?;
        let mut out = String::new();
        ch.read_to_string(&mut out)?;
        let mut errs = String::new();
        let _ = ch.stderr().read_to_string(&mut errs);
        ch.wait_close().map_err(se)?;
        match ch.exit_status().map_err(se)? {
            0 => Ok(out),
            _ if errs.contains("No such file") => Err(err(io::ErrorKind::NotFound, errs.trim())),
            _ if errs.contains("Permission denied") => Err(err(io::ErrorKind::PermissionDenied, errs.trim())),
            _ => Err(other(errs.trim())),
        }
    }
}

/// `stat -c '%U|%G|%a|%s|%F'`: owner, group, octal mode, size, kind.
fn parse_stat(line: &str) -> Option<Attrs> {
    let f: Vec<&str> = line.split('|').collect();
    let [owner, group, mode, size, kind] = f.as_slice() else { return None };
    Some(Attrs { owner: owner.to_string(), group: group.to_string(), mode: u32::from_str_radix(mode, 8).ok()?, size: size.parse().ok()?, is_dir: *kind == "directory" })
}

/// The mode for folders with "add X": x wherever r is given.
pub fn with_x(mode: u32) -> u32 {
    mode | ((mode & 0o444) >> 2)
}

/// Key exchange algorithms the library can do, in its own order of preference.
pub fn kex_algorithms() -> Vec<String> {
    // "ext-info-c" and "kex-strict-..." are protocol markers in the same list, not algorithms.
    let algs = ssh2::Session::new().ok().and_then(|s| s.supported_algs(ssh2::MethodType::Kex).ok()).unwrap_or_default();
    algs.into_iter().filter(|a| !a.starts_with("ext-info") && !a.starts_with("kex-strict")).map(String::from).collect()
}

/// Answers every keyboard-interactive prompt with the password.
struct Answer<'a>(&'a str);

impl ssh2::KeyboardInteractivePrompt for Answer<'_> {
    fn prompt<'b>(&mut self, _user: &str, _instructions: &str, prompts: &[ssh2::Prompt<'b>]) -> Vec<String> {
        prompts.iter().map(|_| self.0.to_string()).collect()
    }
}

/// Logs in with what the connection has and the server takes, in WinSCP's order:
/// key file, agent (Pageant), password, keyboard-interactive.
fn login(sess: &ssh2::Session, c: &Conn, user: &str) -> io::Result<()> {
    let offered = sess.auth_methods(user).unwrap_or("").to_string();
    let has = |m: &str| offered.split(',').any(|x| x == m);
    let mut last = None;
    if !c.key_file.trim().is_empty() {
        let pass = (!c.password.is_empty()).then_some(c.password.as_str());
        match sess.userauth_pubkey_file(user, None, Path::new(c.key_file.trim()), pass) {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
    }
    if c.agent && has("publickey") && !sess.authenticated() {
        match sess.userauth_agent(user) {
            Ok(()) => return Ok(()),
            // No agent running is no error of the login.
            Err(e) if c.key_file.trim().is_empty() && c.password.is_empty() => last = Some(e),
            Err(_) => {}
        }
    }
    // With a key file the password field holds the key's passphrase.
    if c.key_file.trim().is_empty() && !c.password.is_empty() {
        if has("password") {
            match sess.userauth_password(user, &c.password) {
                Ok(()) => return Ok(()),
                Err(e) => last = Some(e),
            }
        }
        if c.kbd && has("keyboard-interactive") && !sess.authenticated() {
            match sess.userauth_keyboard_interactive(user, &mut Answer(&c.password)) {
                Ok(()) => return Ok(()),
                Err(e) => last = Some(e),
            }
        }
    }
    if sess.authenticated() {
        return Ok(());
    }
    let why = last.map_or_else(|| sc_api::trf("rm_auth_none", &[&offered]), |e| e.message().to_string());
    Err(crate::util::auth_err(sc_api::trf("rm_auth_failed", &[user, &why])))
}

fn item(name: String, st: &FileStat) -> Item {
    Item { name, is_dir: st.is_dir(), size: st.size.unwrap_or(0), modified: st.mtime.and_then(|t| from_unix(t as i64)) }
}

/// One line of `ls -la --time-style=+%s`: mode links owner group size epoch name.
fn parse_ls(line: &str) -> Option<Item> {
    let mode = line.split_whitespace().next()?;
    let mut rest = line;
    // Skip the first six columns, keeping the name's own spaces.
    for _ in 0..6 {
        rest = rest.trim_start();
        rest = &rest[rest.find(char::is_whitespace)?..];
    }
    let cols: Vec<&str> = line.split_whitespace().take(6).collect();
    let size = cols.get(4)?.parse().ok()?;
    let t = cols.get(5)?.parse::<i64>().ok();
    let mut name = rest.trim_start().to_string();
    if mode.starts_with('l') {
        if let Some(i) = name.find(" -> ") {
            name.truncate(i);
        }
    }
    (name != "." && name != "..").then(|| Item { name, is_dir: mode.starts_with('d'), size, modified: t.and_then(from_unix) })
}

/// Reads exactly the file's bytes from an SCP channel, then closes it.
struct ScpRead {
    ch: ssh2::Channel,
    left: u64,
}

impl Read for ScpRead {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        let n = b.len().min(self.left as usize);
        let n = self.ch.read(&mut b[..n])?;
        self.left -= n as u64;
        Ok(n)
    }
}

impl Drop for ScpRead {
    fn drop(&mut self) {
        let _ = self.ch.send_eof();
        let _ = self.ch.close();
    }
}

struct ScpWrite(ssh2::Channel);

impl Write for ScpWrite {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl RemoteWriter for ScpWrite {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.0.send_eof().map_err(se)?;
        self.0.wait_eof().map_err(se)?;
        self.0.close().map_err(se)?;
        self.0.wait_close().map_err(se)
    }
}

struct SftpWrite(ssh2::File);

impl Write for SftpWrite {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl RemoteWriter for SftpWrite {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.0.flush()?;
        self.0.close().map_err(se)
    }
}

impl Session for Ssh {
    fn home(&mut self) -> io::Result<String> {
        // Windows OpenSSH has no "/" folder: its home is "/C:/Users/name".
        let p = match &self.sftp {
            Some(sftp) => sftp.realpath(Path::new(".")).map_err(se)?.to_string_lossy().replace('\\', "/"),
            None => {
                let mut ch = self.sess.channel_session().map_err(se)?;
                ch.exec("pwd").map_err(se)?;
                let mut s = String::new();
                ch.read_to_string(&mut s)?;
                let _ = ch.wait_close();
                s.trim().to_string()
            }
        };
        Ok(if p.starts_with('/') { p } else { "/".into() })
    }
    fn list(&mut self, dir: &str) -> io::Result<Vec<Item>> {
        if let Some(sftp) = &self.sftp {
            let v = sftp.readdir(Path::new(dir)).map_err(se)?;
            return Ok(v
                .into_iter()
                .filter_map(|(p, st)| {
                    let n = p.file_name()?.to_string_lossy().into_owned();
                    (n != "." && n != "..").then(|| item(n, &st))
                })
                .collect());
        }
        let out = self.exec(&format!("LC_ALL=C ls -la --time-style=+%s -- {}", sh_quote(dir)))?;
        Ok(out.lines().skip_while(|l| l.starts_with("total")).filter_map(parse_ls).collect())
    }

    fn stat(&mut self, path: &str) -> io::Result<Option<RStat>> {
        if let Some(sftp) = &self.sftp {
            return match sftp.stat(Path::new(path)) {
                Ok(st) => Ok(Some(RStat { is_dir: st.is_dir(), size: st.size.unwrap_or(0), modified: st.mtime.and_then(|t| from_unix(t as i64)) })),
                Err(e) => match se(e) {
                    e if e.kind() == io::ErrorKind::NotFound => Ok(None),
                    e => Err(e),
                },
            };
        }
        match self.exec(&format!("LC_ALL=C stat -c '%F|%s|%Y' -- {}", sh_quote(path))) {
            Ok(s) => {
                let mut f = s.trim().split('|');
                let kind = f.next().unwrap_or("");
                let size = f.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                let t = f.next().and_then(|x| x.parse::<i64>().ok()).and_then(from_unix);
                Ok(Some(RStat { is_dir: kind == "directory", size, modified: t }))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn open(&mut self, path: &str, offset: u64) -> io::Result<Box<dyn Read + Send>> {
        if let Some(sftp) = self.sftp.as_ref().filter(|_| !self.scp) {
            let mut f = sftp.open(Path::new(path)).map_err(se)?;
            if offset > 0 {
                f.seek(SeekFrom::Start(offset))?;
            }
            return Ok(Box::new(f));
        }
        let (ch, st) = self.sess.scp_recv(Path::new(path)).map_err(se)?;
        Ok(Box::new(ScpRead { ch, left: st.size() }))
    }

    fn create(&mut self, path: &str, offset: u64, size: u64) -> io::Result<Box<dyn RemoteWriter>> {
        if let Some(sftp) = self.sftp.as_ref().filter(|_| !self.scp) {
            let flags = if offset > 0 { OpenFlags::WRITE } else { OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE };
            let mut f = sftp.open_mode(Path::new(path), flags, 0o644, OpenType::File).map_err(se)?;
            if offset > 0 {
                f.seek(SeekFrom::Start(offset))?;
            }
            return Ok(Box::new(SftpWrite(f)));
        }
        let ch = self.sess.scp_send(Path::new(path), 0o644, size, None).map_err(se)?;
        Ok(Box::new(ScpWrite(ch)))
    }

    fn mkdir(&mut self, path: &str) -> io::Result<()> {
        if let Some(sftp) = &self.sftp {
            return sftp.mkdir(Path::new(path), 0o755).map_err(se);
        }
        self.exec(&format!("mkdir -- {}", sh_quote(path))).map(drop)
    }

    fn remove(&mut self, path: &str, is_dir: bool) -> io::Result<()> {
        if let Some(sftp) = &self.sftp {
            return if is_dir { sftp.rmdir(Path::new(path)) } else { sftp.unlink(Path::new(path)) }.map_err(se);
        }
        let cmd = if is_dir { "rmdir" } else { "rm -f" };
        self.exec(&format!("{cmd} -- {}", sh_quote(path))).map(drop)
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        if let Some(sftp) = &self.sftp {
            let flags = RenameFlags::OVERWRITE | RenameFlags::ATOMIC | RenameFlags::NATIVE;
            return match sftp.rename(Path::new(from), Path::new(to), Some(flags)) {
                Ok(()) => Ok(()),
                // Older servers (SFTP v3) refuse overwriting renames: remove the target first.
                Err(_) => {
                    let _ = sftp.unlink(Path::new(to));
                    sftp.rename(Path::new(from), Path::new(to), None).map_err(se)
                }
            };
        }
        self.exec(&format!("mv -f -- {} {}", sh_quote(from), sh_quote(to))).map(drop)
    }

    fn alive(&mut self) -> bool {
        self.sess.keepalive_send().is_ok()
    }

    fn attrs(&mut self, path: &str) -> io::Result<Attrs> {
        // A shell knows the names; an SFTP-only account (no shell) gives the ids.
        match self.exec(&format!("LC_ALL=C stat -c '%U|%G|%a|%s|%F' -- {}", sh_quote(path))) {
            Ok(out) => parse_stat(out.trim()).ok_or_else(|| other(out.trim())),
            Err(e) => {
                let Some(sftp) = &self.sftp else { return Err(e) };
                let st = sftp.stat(Path::new(path)).map_err(se)?;
                let id = |v: Option<u32>| v.map(|n| n.to_string()).unwrap_or_default();
                Ok(Attrs { owner: id(st.uid), group: id(st.gid), mode: st.perm.unwrap_or(0) & 0o7777, size: st.size.unwrap_or(0), is_dir: st.is_dir() })
            }
        }
    }

    fn set_attrs(&mut self, path: &str, ch: &Change) -> io::Result<()> {
        let q = sh_quote(path);
        let mut cmds = Vec::new();
        if ch.owner.is_some() || ch.group.is_some() {
            let who = format!("{}{}", ch.owner.as_deref().unwrap_or(""), ch.group.as_deref().map(|g| format!(":{g}")).unwrap_or_default());
            cmds.push(format!("chown {}-- {} {q}", if ch.recursive { "-R " } else { "" }, sh_quote(&who)));
        }
        if let Some(m) = ch.mode {
            if ch.recursive && ch.add_x {
                cmds.push(format!("find {q} -type d -exec chmod {:o} {{}} +", with_x(m)));
                cmds.push(format!("find {q} ! -type d -exec chmod {m:o} {{}} +"));
            } else {
                cmds.push(format!("chmod {}{m:o} -- {q}", if ch.recursive { "-R " } else { "" }));
            }
        }
        if cmds.is_empty() {
            return Ok(());
        }
        match self.exec(&cmds.join(" && ")) {
            Ok(_) => Ok(()),
            // No shell: the mode of this one item through SFTP; the rest needs a shell.
            Err(e) => match (&self.sftp, ch.mode) {
                (Some(sftp), Some(m)) if !ch.recursive && ch.owner.is_none() && ch.group.is_none() && e.kind() == io::ErrorKind::Other => {
                    let st = FileStat { size: None, uid: None, gid: None, perm: Some(m), atime: None, mtime: None };
                    sftp.setstat(Path::new(path), st).map_err(se)
                }
                _ => Err(e),
            },
        }
    }

    fn tree_size(&mut self, path: &str) -> io::Result<u64> {
        let out = self.exec(&format!("LC_ALL=C du -sb -- {}", sh_quote(path)))?;
        out.split_whitespace().next().and_then(|n| n.parse().ok()).ok_or_else(|| other(out.trim()))
    }

    fn checksum(&mut self, path: &str, alg: &str) -> io::Result<String> {
        let tool = match alg {
            "md5" | "sha1" | "sha256" | "sha512" => format!("{alg}sum"),
            _ => return Err(io::Error::from(io::ErrorKind::Unsupported)),
        };
        let out = self.exec(&format!("{tool} -- {}", sh_quote(path)))?;
        out.split_whitespace().next().map(str::to_string).ok_or_else(|| other(out.trim()))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ls_lines() {
        let i = super::parse_ls("-rw-r--r-- 1 me  grp  1234 1700000000 a  b.txt").unwrap();
        assert_eq!((i.name.as_str(), i.size, i.is_dir), ("a  b.txt", 1234, false));
        let d = super::parse_ls("drwxr-xr-x 2 me grp 4096 1700000000 dir").unwrap();
        assert!(d.is_dir);
        assert_eq!(super::parse_ls("lrwxrwxrwx 1 me grp 4 1700000000 ln -> x").unwrap().name, "ln");
        assert!(super::parse_ls("drwxr-xr-x 2 me grp 4096 1700000000 .").is_none());
        let a = super::parse_stat("nobody|nogroup|777|4096|directory").unwrap();
        assert_eq!((a.owner.as_str(), a.group.as_str(), a.mode, a.is_dir), ("nobody", "nogroup", 0o777, true));
        assert_eq!(super::with_x(0o644), 0o755);
        assert_eq!(super::with_x(0o600), 0o700);
    }
}
