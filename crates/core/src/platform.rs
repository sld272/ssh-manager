//! What differs between the systems the client runs on: where OpenSSH and our own programs live, private
//! temporary files, and how paths are written into OpenSSH configuration.
use crate::{Error, Result};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// An executable's file name on this system: "ssh-manager" here is "ssh-manager.exe" on Windows.
pub fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// An OpenSSH program: ssh, sftp, ssh-keygen or ssh-keyscan.
///
/// On Windows the PATH can put Git for Windows' MSYS build first, which cannot reach the Windows ssh-agent
/// and reads paths its own way, so the Win32 port is preferred: a separately installed release in Program
/// Files, then the one that ships with Windows. Other systems use whatever the PATH names.
pub fn openssh(name: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let mut places = vec![];
        if let Some(dir) = std::env::var_os("ProgramFiles") {
            places.push(PathBuf::from(dir).join("OpenSSH"));
        }
        if let Some(dir) = std::env::var_os("SystemRoot") {
            places.push(PathBuf::from(dir).join("System32").join("OpenSSH"));
        }
        if let Some(found) = places
            .into_iter()
            .map(|dir| dir.join(exe(name)))
            .find(|p| p.is_file())
        {
            return found;
        }
    }
    PathBuf::from(name)
}

/// A command that opens no window of its own: a console program started from the desktop app would
/// otherwise flash a console window on Windows.
pub fn background(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    command
}

/// Where private temporary directories go. Their paths reach OpenSSH command lines unquoted (ProxyJump
/// passes `-F` on), so they must not contain spaces: macOS keeps the data directory under "Application
/// Support", and a Windows account name can contain a space.
pub fn temp_root() -> PathBuf {
    #[cfg(windows)]
    {
        let dir = std::env::temp_dir();
        if dir.to_string_lossy().contains(' ') {
            return short_path(&dir);
        }
        dir
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/tmp")
    }
}

/// The 8.3 form of `path`, which has no spaces; `path` itself when the volume keeps no short names.
#[cfg(windows)]
fn short_path(path: &Path) -> PathBuf {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let needed = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 {
        return path.into();
    }
    let mut buffer = vec![0u16; needed as usize];
    let written = unsafe { GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), needed) };
    if written == 0 || written >= needed {
        return path.into();
    }
    buffer.truncate(written as usize);
    PathBuf::from(std::ffi::OsString::from_wide(&buffer))
}

/// A local path as OpenSSH programs should read it. The Win32 port accepts "C:/Users/..." everywhere,
/// while a backslash can be taken as an escape: by sftp's glob, in an Include pattern, or in a command
/// line OpenSSH builds itself.
pub fn ssh_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// Whether `s` names a file on this machine by its full path: "/..." everywhere, and on Windows also a
/// drive or network path such as "C:\Users\me\.ssh\id_ed25519" or the agent's "\\.\pipe\openssh-ssh-agent".
pub fn is_local_absolute(s: &str) -> bool {
    s.starts_with('/') || (cfg!(windows) && Path::new(s).is_absolute())
}

/// Where the installer puts the command-line tool and its credential helper.
pub fn install_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        directories::BaseDirs::new()
            .map(|d| d.data_local_dir().join("Programs").join("ssh-manager"))
            .ok_or_else(|| Error::new("home_unavailable", "无法确定用户目录"))
    }
    #[cfg(not(windows))]
    {
        Ok(crate::importer::home()?.join(".local").join("bin"))
    }
}

/// The local account name, which OpenSSH logs in as when a host names no user.
pub fn user() -> Result<String> {
    let name = if cfg!(windows) { "USERNAME" } else { "USER" };
    std::env::var(name).map_err(|_| Error::new("user_unavailable", "无法确定当前用户名"))
}

/// The pipe the Windows ssh-agent service listens on; OpenSSH for Windows uses it when SSH_AUTH_SOCK is unset.
pub const WINDOWS_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

/// Whether an ssh-agent listens at `socket`. A named pipe is looked up in the pipe directory: opening it
/// to check would take one of the agent's connections.
pub fn agent_available(socket: &str) -> bool {
    #[cfg(windows)]
    {
        const PIPES: &str = r"\\.\pipe\";
        if let Some(name) = socket
            .get(..PIPES.len())
            .filter(|p| p.replace('/', "\\").eq_ignore_ascii_case(PIPES))
            .map(|_| &socket[PIPES.len()..])
        {
            return std::fs::read_dir(PIPES).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name))
            });
        }
    }
    Path::new(socket).exists()
}

/// Creates `path` and its parents, readable only by this account. On Windows that is an ACL of its own
/// rather than the parent's: OpenSSH refuses a config file that any other account can change, and files
/// created inside inherit it.
pub fn private_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(windows)]
    {
        std::fs::create_dir_all(path)?;
        restrict(path)?;
    }
    Ok(())
}

/// Makes an existing file readable only by this account; see `private_dir` for Windows.
pub fn private_file(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(windows)]
    restrict(path)?;
    Ok(())
}

/// Replaces the ACL of `path` with full control for this account, SYSTEM and Administrators, the only
/// accounts OpenSSH for Windows accepts on a private file, and stops it inheriting anything from its parent.
#[cfg(windows)]
fn restrict(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, LocalFree},
        Security::{
            ACL,
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
            },
            DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
            PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
            TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    let error = std::io::Error::last_os_error;
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(error());
        }
        let mut length = 0u32;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut length);
        // u64 elements keep the TOKEN_USER at the start of the buffer aligned.
        let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
        let read = GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        );
        CloseHandle(token);
        if read == 0 {
            return Err(error());
        }
        let user = &*(buffer.as_ptr() as *const TOKEN_USER);
        let mut text = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
            return Err(error());
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(
            text,
            (0..).take_while(|&i| *text.add(i) != 0).count(),
        ));
        LocalFree(text.cast());
        let sddl: Vec<u16> = format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")
            .encode_utf16()
            .chain([0])
            .collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(error());
        }
        let (mut present, mut defaulted) = (0, 0);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let found = GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted);
        let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let result = if found == 0 {
            Err(error())
        } else {
            match SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null(),
            ) {
                0 => Ok(()),
                code => Err(std::io::Error::from_raw_os_error(code as i32)),
            }
        };
        LocalFree(descriptor);
        result
    }
}

/// A new private temporary directory under `temp_root`.
pub fn private_temp_dir(prefix: &str) -> std::io::Result<tempfile::TempDir> {
    let directory = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(temp_root())?;
    #[cfg(windows)]
    restrict(directory.path())?;
    Ok(directory)
}

/// `path` with symbolic links resolved. On Windows this is the ordinary "C:\..." form rather than the
/// "\\?\C:\..." one, which OpenSSH and glob patterns do not understand.
pub fn canonicalize(path: &Path) -> std::io::Result<PathBuf> {
    dunce::canonicalize(path)
}
