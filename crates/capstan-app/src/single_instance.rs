//! 单实例互斥与命令行路径转发。
//!
//! 同一个 `data_dir` 只允许一个主实例。多进程同时写 SQLite 与 JSON 小状态，或在
//! Windows 上争抢日志轮转，会互相覆盖甚至触发安全模式；「用本应用打开」也需要把
//! 文件交给已在运行的窗口。
//!
//! 互斥用操作系统句柄而非锁文件存在性判断。Windows 以 `share_mode(0)` 独占打开锁
//! 文件，Unix 用 `UnixListener` 绑定 socket，进程退出（含崩溃）时内核自动释放，
//! 不留永久锁死的残留。第二个实例把路径写入投递目录后退出，主实例轮询导入。

use std::io;
use std::path::{Path, PathBuf};

/// 主实例轮询投递目录的间隔。投递是一次本地小文件读写，延迟 300ms 用户无感。
pub const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(300);

/// 投递目录名，位于 `data_dir` 下。
const QUEUE_DIR: &str = "import-queue";
/// Windows 用的锁文件名；残留无碍，真正起作用的是独占句柄。
#[cfg(windows)]
const LOCK_FILE: &str = "single-instance.lock";
/// Unix 用的 socket 文件名；崩溃残留会在下次启动时被连接探测识别并清理。
#[cfg(unix)]
const LOCK_SOCKET: &str = "single-instance.sock";
/// 投递文件后缀，轮询只认它，临时文件不会被误读。
const QUEUE_SUFFIX: &str = "paths";

/// 单实例的获取结果。
pub enum Acquire {
    /// 本进程是主实例，持有锁并负责轮询投递目录。
    Primary(SingleInstance),
    /// 已有实例在运行，本进程应尽快退出。
    AlreadyRunning,
    /// 锁机制不可用（磁盘或权限异常）。为避免完全无法启动，按无保护方式继续。
    Unavailable(io::Error),
}

/// 主实例持有的互斥句柄。`_lock` 必须在整个进程生命周期内存活，drop 即释放互斥。
pub struct SingleInstance {
    queue_dir: PathBuf,
    _lock: Lock,
}

impl SingleInstance {
    /// 尝试成为主实例。已有实例时把 `paths` 投递给它。
    pub fn acquire(data_dir: &Path, paths: &[PathBuf]) -> Acquire {
        if let Err(error) = std::fs::create_dir_all(data_dir) {
            return Acquire::Unavailable(error);
        }
        let queue_dir = data_dir.join(QUEUE_DIR);
        match lock(data_dir) {
            Ok(lock) => {
                let instance = Self {
                    queue_dir,
                    _lock: lock,
                };
                // 上次崩溃可能留下没人读取的投递，直接清掉，避免把陈年路径当成
                // 用户本次的操作再导入一遍。
                discard_stale(&instance.queue_dir);
                Acquire::Primary(instance)
            }
            Err(LockError::Held) => {
                if let Err(error) = deliver(&queue_dir, paths) {
                    // 投递失败也不能放第二个实例进来，宁可让用户重试打开。
                    log::error!("已有 Capstan 实例在运行，但转发启动参数失败：{error}");
                }
                Acquire::AlreadyRunning
            }
            Err(LockError::Io(error)) => Acquire::Unavailable(error),
        }
    }

    pub fn queue_dir(&self) -> &Path {
        &self.queue_dir
    }
}

/// 取出投递目录中的路径。目录读写都失败时只记日志并返回空。
pub fn drain_queue(queue_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(queue_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension == QUEUE_SUFFIX)
        })
        .collect();
    // 按文件名排序，保证同一次启动的多个文件按投递顺序导入。
    files.sort();

    let mut out = Vec::new();
    for file in files {
        match std::fs::read(&file) {
            Ok(bytes) => out.extend(decode_paths(&bytes)),
            Err(error) => log::warn!("读取导入投递失败 {}：{error}", file.display()),
        }
        if let Err(error) = std::fs::remove_file(&file) {
            log::warn!("清理导入投递失败 {}：{error}", file.display());
        }
    }
    out
}

/// 启动时清空遗留投递，不导入其中内容。
fn discard_stale(queue_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(queue_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == QUEUE_SUFFIX)
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 把路径写成一次投递。先写临时文件再原子改名，主实例不会读到半截内容。
fn deliver(queue_dir: &Path, paths: &[PathBuf]) -> io::Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(queue_dir)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let name = format!("{:010}-{}-{nonce}", std::process::id(), nonce % 1_000_000);
    let staging = queue_dir.join(format!(".{name}.{QUEUE_SUFFIX}.tmp"));
    let target = queue_dir.join(format!("{name}.{QUEUE_SUFFIX}"));
    std::fs::write(&staging, encode_paths(paths))?;
    if let Err(error) = std::fs::rename(&staging, &target) {
        let _ = std::fs::remove_file(&staging);
        return Err(error);
    }
    Ok(())
}

/// 路径以 NUL 分隔。Windows 路径不允许 NUL，Unix 上 NUL 也不是合法文件名字节。
fn encode_paths(paths: &[PathBuf]) -> Vec<u8> {
    let mut body = Vec::new();
    for path in paths {
        // 非 UTF-8 路径在 Unix 上极少见；投递通道只承载「打开方式」的常见路径。
        body.extend_from_slice(path.to_string_lossy().as_bytes());
        body.push(0);
    }
    body
}

fn decode_paths(bytes: &[u8]) -> Vec<PathBuf> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|segment| !segment.is_empty())
        .map(|segment| PathBuf::from(String::from_utf8_lossy(segment).into_owned()))
        .collect()
}

/// 锁的获取失败原因。磁盘与权限错误以及「已被占用」必须区分，前者不应阻止启动。
enum LockError {
    Held,
    Io(io::Error),
}

#[cfg(windows)]
struct Lock {
    _file: std::fs::File,
}

#[cfg(windows)]
fn lock(data_dir: &Path) -> Result<Lock, LockError> {
    use std::os::windows::fs::OpenOptionsExt;

    // `share_mode(0)` 拒绝任何其他打开请求，第二个实例会拿到 ERROR_SHARING_VIOLATION
    // （32）或 ERROR_LOCK_VIOLATION（33）。句柄随进程退出自动关闭，无需清理。
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        // 只借文件句柄做互斥，绝不能截断已有内容。
        .truncate(false)
        .share_mode(0)
        .open(data_dir.join(LOCK_FILE))
    {
        Ok(file) => Ok(Lock { _file: file }),
        Err(error) if matches!(error.raw_os_error(), Some(32 | 33)) => Err(LockError::Held),
        Err(error) => Err(LockError::Io(error)),
    }
}

#[cfg(unix)]
struct Lock {
    _listener: std::os::unix::net::UnixListener,
    path: PathBuf,
}

#[cfg(unix)]
impl Drop for Lock {
    fn drop(&mut self) {
        // 正常退出时一并清理 socket 文件；崩溃残留由下次 `lock` 的连接探测识别。
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn lock(data_dir: &Path) -> Result<Lock, LockError> {
    use std::os::unix::net::{UnixListener, UnixStream};

    let path = data_dir.join(LOCK_SOCKET);
    match UnixListener::bind(&path) {
        Ok(listener) => Ok(Lock {
            _listener: listener,
            path,
        }),
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            // 能连上说明主实例还活着；连不上就是上次崩溃留下的 socket 文件。
            if UnixStream::connect(&path).is_ok() {
                return Err(LockError::Held);
            }
            let _ = std::fs::remove_file(&path);
            match UnixListener::bind(&path) {
                Ok(listener) => Ok(Lock {
                    _listener: listener,
                    path,
                }),
                Err(error) if error.kind() == io::ErrorKind::AddrInUse => Err(LockError::Held),
                Err(error) => Err(LockError::Io(error)),
            }
        }
        Err(error) => Err(LockError::Io(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::{Acquire, LockError, SingleInstance, decode_paths, encode_paths, lock};
    use std::path::PathBuf;

    fn sample_paths() -> Vec<PathBuf> {
        vec![
            PathBuf::from("/music/one.flac"),
            PathBuf::from("/music/two album/three.mp3"),
        ]
    }

    /// NUL 分隔要能原样往返，空段（连续 NUL 或结尾 NUL）被忽略。
    #[test]
    fn path_list_round_trips() {
        let body = encode_paths(&sample_paths());
        assert_eq!(decode_paths(&body), sample_paths());
        assert!(decode_paths(&[0, 0]).is_empty());
    }

    /// 第二个实例必须拿到「已被占用」，并且路径已经落到主实例的投递目录里。
    #[test]
    fn second_instance_delivers_to_the_primary() {
        let dir = tempfile::tempdir().expect("临时目录");
        let Acquire::Primary(first) = SingleInstance::acquire(dir.path(), &[]) else {
            panic!("首个实例应成为主实例");
        };
        assert!(matches!(
            SingleInstance::acquire(dir.path(), &sample_paths()),
            Acquire::AlreadyRunning
        ));
        assert_eq!(
            super::drain_queue(first.queue_dir()),
            sample_paths(),
            "第二实例的路径应交给主实例"
        );
        assert!(
            super::drain_queue(first.queue_dir()).is_empty(),
            "投递读取后必须删除，不能重复导入"
        );
    }

    /// 主实例启动时丢弃上次崩溃遗留的投递，不把陈年路径当成用户操作。
    #[test]
    fn stale_deliveries_are_discarded_on_startup() {
        let dir = tempfile::tempdir().expect("临时目录");
        let queue = dir.path().join("import-queue");
        std::fs::create_dir_all(&queue).expect("建投递目录");
        std::fs::write(queue.join("0000000001-1-1.paths"), b"old\0").expect("写遗留投递");

        let Acquire::Primary(first) = SingleInstance::acquire(dir.path(), &[]) else {
            panic!("首个实例应成为主实例");
        };
        assert!(
            super::drain_queue(first.queue_dir()).is_empty(),
            "遗留投递不应被导入"
        );
    }

    /// 锁被持有时再次获取必须报「占用」，而不是被当成磁盘错误放行。
    #[test]
    fn lock_reports_held_while_alive() {
        let dir = tempfile::tempdir().expect("临时目录");
        let Ok(_held) = lock(dir.path()) else {
            panic!("首次加锁应成功");
        };
        assert!(matches!(lock(dir.path()), Err(LockError::Held)));
    }
}
