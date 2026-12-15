//! 在专用 MTA 线程内持有 Media Foundation 对象。跨线程只传命令和 PCM。
#![cfg(windows)]

use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{GUID, HSTRING};

const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy)]
pub struct Format {
    pub rate: u32,
    pub channels: u16,
    pub duration: Option<Duration>,
}

enum Command {
    Read,
    Seek(i64),
}

pub struct Reader {
    pub format: Format,
    tx: Sender<Command>,
    rx: Receiver<Result<Vec<f32>>>,
}

impl Reader {
    pub fn open(path: &Path) -> Result<Self> {
        // 先解析本地文件路径，不能把任意 URL 交给系统解析器。
        // canonicalize 会产生 Media Foundation 误识别为网络地址的扩展路径前缀。
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        let path = match path.components().next() {
            Some(std::path::Component::Prefix(prefix))
                if matches!(prefix.kind(), std::path::Prefix::VerbatimDisk(_)) =>
            {
                use std::os::windows::ffi::{OsStrExt, OsStringExt};
                let units: Vec<_> = path.as_os_str().encode_wide().skip(4).collect();
                std::path::PathBuf::from(std::ffi::OsString::from_wide(&units))
            }
            _ => path,
        };
        if !path.is_file() {
            return Err("无效的音频文件".into());
        }
        let (tx, commands) = mpsc::channel();
        let (reply, rx) = mpsc::channel();
        let (init, ready) = mpsc::channel();
        std::thread::Builder::new()
            .name("capstan-wma".into())
            .spawn(move || {
                let result = run(&path, &init, commands, reply);
                if let Err(err) = result {
                    let _ = init.send(Err(err));
                }
            })
            .map_err(|err| err.to_string())?;
        let format = ready.recv().map_err(|e| e.to_string())??;
        Ok(Self { format, tx, rx })
    }

    fn request(&self, cmd: Command) -> Result<Vec<f32>> {
        self.tx.send(cmd).map_err(|err| err.to_string())?;
        self.rx.recv().map_err(|err| err.to_string())?
    }

    pub fn read(&mut self) -> Result<Vec<f32>> {
        self.request(Command::Read)
    }

    pub fn seek(&mut self, time: Duration) -> Result<()> {
        let ticks = i64::try_from(time.as_nanos() / 100).map_err(|e| e.to_string())?;
        self.request(Command::Seek(ticks)).map(drop)
    }
}

struct Com;
impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: 仅在本线程 CoInitializeEx 成功后构造，且留在该线程。
        unsafe {
            CoUninitialize();
        }
    }
}
struct Media;
impl Drop for Media {
    fn drop(&mut self) {
        // SAFETY: 对应本线程的一次 MFStartup，在 reader 已释放后执行。
        unsafe {
            let _ = MFShutdown();
        }
    }
}

fn run(
    path: &Path,
    init: &Sender<Result<Format>>,
    commands: Receiver<Command>,
    reply: Sender<Result<Vec<f32>>>,
) -> Result<()> {
    let url = HSTRING::from(path.as_os_str());
    // SAFETY: 新建的工作线程独占 COM 环境；初始化和销毁顺序由局部变量保证。
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }.map_err(message)?;
    let _com = Com;
    // SAFETY: COM 已初始化；所有 MF 接口均在该线程创建、使用和销毁。
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(message)?;
    let _media = Media;
    let (reader, format, float) = configure(&url).map_err(message)?;
    if init.send(Ok(format)).is_err() {
        return Ok(());
    }
    let mut target = None;
    for cmd in commands {
        let result = match cmd {
            Command::Seek(ticks) => {
                let pos = PROPVARIANT::from(ticks);
                // SAFETY: GUID_NULL 使用 100 ns 时间单位，pos 为对应的 VT_I8。
                unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &pos) }
                    .map(|()| {
                        target = Some(ticks);
                        Vec::new()
                    })
                    .map_err(message)
            }
            Command::Read => read(&reader, format, float, &mut target),
        };
        if reply.send(result).is_err() {
            break;
        }
    }
    Ok(())
}

fn message(err: windows::core::Error) -> String {
    err.to_string()
}

fn configure(url: &HSTRING) -> windows::core::Result<(IMFSourceReader, Format, bool)> {
    // SAFETY: 同步 reader 不保存回调指针；所有传入的 GUID 和字符串在调用期间有效。
    unsafe {
        let reader = MFCreateSourceReaderFromURL(url, None)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(AUDIO, true)?;
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        ty.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
        let float = reader.SetCurrentMediaType(AUDIO, None, &ty).is_ok();
        if !float {
            ty.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            ty.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            reader.SetCurrentMediaType(AUDIO, None, &ty)?;
        }
        let actual = reader.GetCurrentMediaType(AUDIO)?;
        let rate = actual.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
        let channels = actual.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?;
        let bits = actual.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)?;
        if rate == 0 || !(1..=32).contains(&channels) || bits != if float { 32 } else { 16 } {
            return Err(windows::core::Error::from_hresult(MF_E_INVALIDMEDIATYPE));
        }
        let duration = reader
            .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
            .ok()
            .and_then(|v| u64::try_from(&v).ok())
            .map(|n| Duration::from_nanos(n.saturating_mul(100)));
        Ok((
            reader,
            Format {
                rate,
                channels: channels as u16,
                duration,
            },
            float,
        ))
    }
}

fn read(
    reader: &IMFSourceReader,
    format: Format,
    float: bool,
    target: &mut Option<i64>,
) -> Result<Vec<f32>> {
    loop {
        let (mut sample, mut flags, mut timestamp) = (None, 0, 0);
        // SAFETY: reader 处于同步模式，所有输出均写入本次调用有效的局部变量。
        unsafe {
            reader.ReadSample(
                AUDIO,
                0,
                None,
                Some(&mut flags),
                Some(&mut timestamp),
                Some(&mut sample),
            )
        }
        .map_err(message)?;
        if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) as u32
            != 0
        {
            return Err("WMA 音轨读取失败或输出格式改变".into());
        }
        let Some(sample) = sample else {
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(Vec::new());
            }
            continue;
        };
        // SAFETY: sample 持有该缓冲区，锁定后只访问当前有效长度，解锁前完成拷贝。
        let data = unsafe {
            let buffer = sample.ConvertToContiguousBuffer().map_err(message)?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0;
            buffer
                .Lock(&mut ptr, None, Some(&mut len))
                .map_err(message)?;
            let bytes = if len == 0 || ptr.is_null() || len as usize > isize::MAX as usize {
                Vec::new()
            } else {
                std::slice::from_raw_parts(ptr, len as usize).to_vec()
            };
            buffer.Unlock().map_err(message)?;
            bytes
        };
        let stride = if float { 4 } else { 2 };
        let frame_size = stride * usize::from(format.channels);
        if !data.len().is_multiple_of(frame_size) {
            return Err("WMA PCM 帧不完整".into());
        }
        let skip = target.map_or(0, |t| {
            let ticks = t.saturating_sub(timestamp).max(0) as u64;
            ticks
                .saturating_mul(u64::from(format.rate))
                .saturating_add(5_000_000)
                / 10_000_000
        });
        if skip >= (data.len() / frame_size) as u64 {
            continue;
        }
        *target = None;
        return Ok(data[skip as usize * frame_size..]
            .chunks_exact(stride)
            .map(|b| {
                if float {
                    f32::from_le_bytes([b[0], b[1], b[2], b[3]])
                } else {
                    f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0
                }
            })
            .collect());
    }
}
