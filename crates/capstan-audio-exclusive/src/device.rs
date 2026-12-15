//! 独占格式协商与流初始化。
//! 候选口径先要声源口径，要不到才按设备混音格式与常用档位退让。

use std::time::Duration;

use capstan_audio_simd::PcmFormat;
use wasapi::{
    AudioClient, AudioRenderClient, BufferFlags, Device, DeviceEnumerator, Direction, Handle,
    SampleType, StreamMode, WasapiError, WaveFormat, initialize_mta, make_simple_channelmask,
};

use crate::error::{ExclusiveError, Result};

/// 候选位宽为（容器位宽, 有效位宽, 样本类型），按优先级降序。
/// 24-in-32 单列一档，不少 USB DAC 在独占模式下只认这种「容器 32 位、24 位有效」的排布，
/// 不给它这一档就只能退到 16-bit。
const BIT_DEPTHS: [(usize, usize, SampleType); 5] = [
    (32, 32, SampleType::Float),
    (32, 32, SampleType::Int),
    (32, 24, SampleType::Int),
    (24, 24, SampleType::Int),
    (16, 16, SampleType::Int),
];

const FALLBACK_RATES: [u32; 11] = [
    384_000, 352_800, 192_000, 176_400, 96_000, 88_200, 48_000, 44_100, 32_000, 22_050, 16_000,
];

// AUDCLNT_E_DEVICE_IN_USE，保留 HRESULT 以便区分格式拒绝与设备占用。
const DEVICE_IN_USE: i32 = 0x8889_000A_u32.cast_signed();
/// 设备仍被占用时的初始化尝试次数。
const INIT_RETRIES: usize = 3;

/// 单次协商的总时限。
const NEGOTIATION_TIMEOUT: Duration = Duration::from_secs(3);

/// 独占模式下设备要求的周期，按 128 字节对齐。Intel HDA 一类设备不对齐会直接拒绝初始化。
const PERIOD_ALIGN_BYTES: u32 = 128;

/// 渲染线程的设备操作；真机实现是 [`ExclusiveStream`]。
pub(crate) use crate::format::{ExclusiveFormat, RenderStream};

/// 初始化好的独占输出。整套 COM 对象都归渲染线程所有，只在那条线程上使用。
pub struct ExclusiveStream {
    pub client: AudioClient,
    buffer_frames: usize,
    silence: Vec<u8>,
    dop: bool,
    pub render: AudioRenderClient,
    pub event: Handle,
    pub format: ExclusiveFormat,
    pub device_name: String,
    /// 这条流真正落在哪台设备上（WASAPI endpoint ID，不含 host 前缀）。
    /// 选定设备已拔出时 `find_device` 会退回默认设备，所以它与请求的设备可能不是同一台。
    pub device_endpoint: String,
}

/// 渲染线程的开流工厂。拿到渲染线程上调用，保证 COM 对象只在创建它的线程里使用。
pub(crate) type OpenStream =
    Box<dyn FnMut(Option<&str>, Option<(u32, u16)>, bool) -> Result<Box<dyn RenderStream>> + Send>;

pub(crate) fn open_stream(
    device: Option<&str>,
    preferred: Option<(u32, u16)>,
    dop: bool,
) -> Result<Box<dyn RenderStream>> {
    ExclusiveStream::open(device, preferred, dop)
        .map(|stream| Box::new(stream) as Box<dyn RenderStream>)
}

impl ExclusiveStream {
    /// 打开独占流。`device_id` 是 `capstan_audio` 那套 `host:endpoint` 形式的稳定标识，
    /// `None` 表示系统默认设备；`preferred` 是声源的口径。
    pub fn open(device_id: Option<&str>, preferred: Option<(u32, u16)>, dop: bool) -> Result<Self> {
        // COM 必须先在这个线程上初始化成 MTA，否则后面每个调用都会失败。
        if !initialize_mta().is_ok() {
            log::warn!("独占输出：COM 初始化失败，继续尝试");
        }

        let enumerator = DeviceEnumerator::new()
            .map_err(|err| ExclusiveError::Initialize(format!("创建设备枚举器失败：{err:?}")))?;
        let (device, device_name, device_endpoint) = find_device(&enumerator, device_id)?;

        if dop
            && !device_id
                .is_some_and(|id| !device_endpoint.is_empty() && endpoint_of(id) == device_endpoint)
        {
            return Err(ExclusiveError::Unsupported(
                "DoP endpoint unavailable".into(),
            ));
        }
        let mut client = device
            .get_iaudioclient()
            .map_err(|err| ExclusiveError::Initialize(format!("取音频客户端失败：{err:?}")))?;

        let mix = client
            .get_mixformat()
            .map_err(|err| ExclusiveError::Initialize(format!("取混音格式失败：{err:?}")))?;
        let mix_rate = mix.get_samplespersec();
        let mix_channels = mix.get_nchannels();

        let (default_period, min_period) = client
            .get_device_period()
            .map_err(|err| ExclusiveError::Initialize(format!("取设备周期失败：{err:?}")))?;

        let mut last_error = String::new();
        let started = std::time::Instant::now();
        for (rate, channels) in candidates(preferred, mix_rate, mix_channels) {
            if started.elapsed() >= NEGOTIATION_TIMEOUT {
                last_error = format!("尝试 {NEGOTIATION_TIMEOUT:?} 后仍未成功（{last_error}）");
                break;
            }

            if dop && preferred != Some((rate, channels)) {
                break;
            }
            for (bits, valid, sample_type) in BIT_DEPTHS {
                if dop && (sample_type != SampleType::Int || valid < 24) {
                    continue;
                }
                let requested = wave_format(bits, valid, sample_type, rate, channels);
                // `is_supported_exclusive_with_quirks` 会连通道掩码的变体一起试，
                // 返回设备真正接受的那一份（可能与我们请求的不完全一样）
                let Ok(accepted) = client.is_supported_exclusive_with_quirks(&requested) else {
                    continue;
                };
                let Some(format) = interpret(&accepted) else {
                    continue;
                };

                if dop
                    && (!format.is_bit_perfect_for(rate, 2)
                        || !matches!(format.samples, PcmFormat::I24 | PcmFormat::I32))
                {
                    continue;
                }
                match initialize(&device, &accepted, default_period.max(min_period)) {
                    Ok(client) => {
                        let buffer_frames = client.get_buffer_size().map_err(|err| {
                            ExclusiveError::Initialize(format!("取设备缓冲大小失败：{err:?}"))
                        })? as usize;
                        let event = client.set_get_eventhandle().map_err(|err| {
                            ExclusiveError::Initialize(format!("取事件句柄失败：{err:?}"))
                        })?;
                        let render = client.get_audiorenderclient().map_err(|err| {
                            ExclusiveError::Initialize(format!("取渲染客户端失败：{err:?}"))
                        })?;

                        log::info!(
                            "独占输出已建立：{device_name} @ {} Hz / {} ch / {}",
                            format.sample_rate,
                            format.channels,
                            format.describe()
                        );
                        let mut silence = vec![0; buffer_frames * usize::from(format.block_align)];
                        if dop {
                            crate::render::pack_dop(&mut silence, format.samples, &[], &mut 0x05);
                        }
                        return Ok(Self {
                            client,
                            buffer_frames,
                            silence,
                            dop,
                            render,
                            event,
                            format,
                            device_name,
                            device_endpoint,
                        });
                    }
                    Err(error) if device_in_use(&error) => {
                        return Err(ExclusiveError::Initialize(format!(
                            "{device_name} 正被占用：{error}"
                        )));
                    }
                    Err(error) => {
                        last_error = error.to_string();
                        // 这台设备上的这次尝试失败了，重新取一个客户端再试下一个格式。
                        client = device.get_iaudioclient().map_err(|err| {
                            ExclusiveError::Initialize(format!("重取音频客户端失败：{err:?}"))
                        })?;
                    }
                }
            }
        }

        Err(ExclusiveError::Unsupported(format!(
            "{device_name} 上找不到可用的独占格式（{last_error}）"
        )))
    }
}

impl RenderStream for ExclusiveStream {
    fn format(&self) -> ExclusiveFormat {
        self.format
    }

    fn device_name(&self) -> &str {
        &self.device_name
    }

    fn device_endpoint(&self) -> &str {
        &self.device_endpoint
    }

    fn start(&self) -> Result<()> {
        let mut flags = BufferFlags::none();
        flags.silent = true;
        self.render
            .write_to_device(&self.silence, (!self.dop).then_some(flags))
            .map_err(|err| ExclusiveError::Initialize(format!("预填独占缓冲失败：{err:?}")))?;
        self.client
            .start_stream()
            .map_err(|err| ExclusiveError::Initialize(format!("启动独占流失败：{err:?}")))
    }

    fn stop(&self) -> Result<()> {
        self.client
            .stop_stream()
            .and_then(|()| self.client.reset_stream())
            .map_err(|err| ExclusiveError::Initialize(format!("停止独占流失败：{err:?}")))
    }

    fn wait_event(&self, timeout_ms: u32) -> Result<bool> {
        match self.event.wait_for_event(timeout_ms) {
            Ok(()) => Ok(true),
            Err(WasapiError::EventTimeout) => Ok(false),
            Err(err) => Err(ExclusiveError::Write(format!("等待设备事件失败：{err:?}"))),
        }
    }

    fn buffer_frames(&self) -> usize {
        self.buffer_frames
    }

    fn available_frames(&self) -> Result<usize> {
        Ok(self.buffer_frames)
    }

    fn probe(&self) -> Result<()> {
        self.client
            .get_current_padding()
            .map(|_| ())
            .map_err(|err| ExclusiveError::Write(format!("探测独占设备失败：{err:?}")))
    }

    fn write(&self, frames: usize, payload: &[u8]) -> Result<()> {
        if frames.checked_mul(usize::from(self.format.block_align)) != Some(payload.len()) {
            return Err(ExclusiveError::Write("音频数据长度与帧数不匹配".into()));
        }
        self.render
            .write_to_device(payload, None)
            .map_err(|err| ExclusiveError::Write(format!("写入设备失败：{err:?}")))
    }
}

/// 按 endpoint 标识找设备，找不到再退回友好名，都没有就用系统默认设备。
/// 一并返回实际那台设备的 endpoint。退回默认之后两者就不是同一个了。
fn find_device(
    enumerator: &DeviceEnumerator,
    device_id: Option<&str>,
) -> Result<(Device, String, String)> {
    let Some(id) = device_id else {
        let device = enumerator
            .get_default_device(Direction::Render)
            .map_err(|err| ExclusiveError::Initialize(format!("取默认输出设备失败：{err:?}")))?;
        let name = device
            .get_friendlyname()
            .unwrap_or_else(|_| "默认输出设备".to_owned());
        let endpoint = device.get_id().unwrap_or_default();
        return Ok((device, name, endpoint));
    };

    let wanted = endpoint_of(id);
    let collection = enumerator
        .get_device_collection(Direction::Render)
        .map_err(|err| ExclusiveError::Initialize(format!("枚举输出设备失败：{err:?}")))?;

    let mut by_name: Option<Device> = None;
    let wanted_name = capstan_audio::device::device_name(id);
    for device in collection.into_iter().flatten() {
        if device.get_id().is_ok_and(|found| found == wanted) {
            let name = device
                .get_friendlyname()
                .unwrap_or_else(|_| wanted.to_owned());
            return Ok((device, name, wanted.to_owned()));
        }
        if by_name.is_none()
            && let Some(wanted_name) = &wanted_name
            && device
                .get_friendlyname()
                .is_ok_and(|name| name == *wanted_name)
        {
            by_name = Some(device);
        }
    }

    if let Some(device) = by_name {
        let name = device
            .get_friendlyname()
            .unwrap_or_else(|_| "输出设备".to_owned());
        let endpoint = device.get_id().unwrap_or_default();
        return Ok((device, name, endpoint));
    }

    log::warn!("输出设备不可用，独占回退默认设备");
    let device = enumerator
        .get_default_device(Direction::Render)
        .map_err(|err| ExclusiveError::Initialize(format!("取默认输出设备失败：{err:?}")))?;
    let name = device
        .get_friendlyname()
        .unwrap_or_else(|_| "默认输出设备".to_owned());
    let endpoint = device.get_id().unwrap_or_default();
    Ok((device, name, endpoint))
}

/// `host:endpoint` 中的 endpoint 部分。cpal 的稳定标识带 host 前缀，WASAPI 侧的标识不含该前缀。
pub(crate) fn endpoint_of(id: &str) -> &str {
    id.split_once(':').map_or(id, |(_, endpoint)| endpoint)
}

/// 候选格式口径，按优先级，声源本身 → 设备混音格式 → 常用档位（各含原声道数与 2 声道）。
fn candidates(preferred: Option<(u32, u16)>, mix_rate: u32, mix_channels: u16) -> Vec<(u32, u16)> {
    let mut out: Vec<(u32, u16)> = Vec::new();
    let mut push = |rate: u32, channels: u16| {
        if rate > 0 && channels > 0 && !out.contains(&(rate, channels)) {
            out.push((rate, channels));
        }
    };

    let wanted_channels = preferred.map_or(mix_channels.max(2), |(_, channels)| channels);
    if let Some((rate, channels)) = preferred {
        push(rate, channels);
    }
    push(mix_rate, mix_channels);
    for rate in FALLBACK_RATES {
        push(rate, wanted_channels);
        push(rate, 2);
    }
    out
}

fn wave_format(
    bits: usize,
    valid: usize,
    sample_type: SampleType,
    sample_rate: u32,
    channels: u16,
) -> WaveFormat {
    let channels = channels as usize;
    // 两声道以内用 WAVEFORMATEX 就够；多声道必须带通道掩码，否则设备多半不认。
    let mask = (channels > 2).then(|| make_simple_channelmask(channels));
    WaveFormat::new(
        bits,
        valid,
        sample_type,
        sample_rate as usize,
        channels,
        mask,
    )
}

/// 把设备接受的 `WaveFormat` 读回成我们的格式。无法识别的容器直接跳过。
fn interpret(accepted: &WaveFormat) -> Option<ExclusiveFormat> {
    let bits = accepted.get_bitspersample();
    let valid = accepted.get_validbitspersample();
    let sample_type = accepted.get_subformat().ok()?;
    // 24-in-32（WAVEFORMATEXTENSIBLE）是 MSB 对齐，24 位有效样本占容器高位、低 8 位补零，
    // 满度电平与 32-bit 完全一致，按 I32 写满即可。这类设备不能因为「有效位宽小于容器」
    // 就被拒绝，否则会无谓地退化到 16-bit。
    let narrow_in_wide = bits == 32 && valid == 24 && sample_type == SampleType::Int;
    if valid != 0 && valid != bits && !narrow_in_wide {
        return None;
    }

    let samples = match (bits, sample_type) {
        (32, SampleType::Float) => PcmFormat::F32,
        (32, SampleType::Int) => PcmFormat::I32,
        (24, SampleType::Int) => PcmFormat::I24,
        (16, SampleType::Int) => PcmFormat::I16,
        _ => return None,
    };

    let channels = accepted.get_nchannels();
    let block_align = accepted.get_blockalign();
    if channels == 0 || block_align != u32::from(channels) * samples.bytes_per_sample() as u32 {
        return None;
    }

    Some(ExclusiveFormat {
        sample_rate: accepted.get_samplespersec(),
        channels,
        samples,
        block_align: block_align as u16,
    })
}

fn device_in_use(error: &WasapiError) -> bool {
    matches!(error, WasapiError::Windows(error) if error.code().0 == DEVICE_IN_USE)
}

/// 格式错误立即回退。设备占用只在同一格式上短暂重试。
fn initialize(
    device: &Device,
    accepted: &WaveFormat,
    requested_period: i64,
) -> std::result::Result<AudioClient, WasapiError> {
    let mut client = device.get_iaudioclient()?;
    let requested_period = requested_period.max(1);
    let period = client
        .calculate_aligned_period_near(requested_period, Some(PERIOD_ALIGN_BYTES), accepted)
        .unwrap_or(requested_period);
    let mode = StreamMode::EventsExclusive { period_hns: period };

    for attempt in 1..INIT_RETRIES {
        match client.initialize_client(accepted, Direction::Render, mode, None) {
            Ok(()) => return Ok(client),
            Err(error) if device_in_use(&error) => {
                std::thread::sleep(Duration::from_millis(100 * attempt as u64));
                drop(client);
                client = device.get_iaudioclient()?;
            }
            Err(error) => return Err(error),
        }
    }
    client.initialize_client(accepted, Direction::Render, mode, None)?;
    Ok(client)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_endpoint_is_stripped_from_the_stable_id() {
        assert_eq!(
            endpoint_of("wasapi:{0.0.0.00000000}.{abc}"),
            "{0.0.0.00000000}.{abc}"
        );
        // 没有 host 前缀时原样返回，其余平台的标识不该被截断。
        assert_eq!(endpoint_of("Speakers"), "Speakers");
    }

    #[test]
    fn the_source_format_is_preferred_over_anything_the_device_likes() {
        let list = candidates(Some((44_100, 2)), 48_000, 2);
        assert_eq!(list[0], (44_100, 2), "声源口径必须排在最前面");
        assert!(list.contains(&(48_000, 2)), "设备混音格式是第二选择");
        assert!(list.contains(&(192_000, 2)), "再不行才退到常用档位");
    }

    #[test]
    fn a_multi_channel_source_keeps_its_channel_count_when_falling_back() {
        let list = candidates(Some((96_000, 6)), 48_000, 2);
        assert_eq!(list[1], (48_000, 2), "设备混音格式原样排第二");
        assert!(list.contains(&(48_000, 6)), "退让时也要试 6 声道");
    }

    #[test]
    fn an_unknown_device_still_yields_candidates() {
        let list = candidates(None, 48_000, 2);
        assert_eq!(list[0], (48_000, 2));
        assert!(!list.is_empty());
        // 去重后，同一口径不该重复出现。
        let mut seen = list.clone();
        seen.dedup();
        assert_eq!(seen.len(), list.len());
    }

    #[test]
    fn accepts_24_in_32_containers_and_writes_them_as_32_bit_int() {
        // 容器的 32 位与 24 位有效数据都是 MSB 对齐，满度与 32-bit 相同，按 I32 写满即可。
        let accepted = wave_format(32, 24, SampleType::Int, 48_000, 2);
        let format = interpret(&accepted).expect("24-in-32 必须被接受");
        assert_eq!(format.samples, PcmFormat::I32);
        assert_eq!(format.block_align, 8, "block align 按容器宽度算");
        assert!(format.is_bit_perfect_for(48_000, 2));
    }

    #[test]
    fn skips_containers_without_a_write_mapping() {
        let accepted = wave_format(32, 20, SampleType::Int, 48_000, 2);
        assert!(interpret(&accepted).is_none(), "20-in-32 没有写入映射");
    }

    #[test]
    fn bit_perfect_only_when_both_rate_and_channels_match() {
        let format = ExclusiveFormat {
            sample_rate: 44_100,
            channels: 2,
            samples: PcmFormat::F32,
            block_align: 8,
        };
        assert!(format.is_bit_perfect_for(44_100, 2));
        assert!(!format.is_bit_perfect_for(48_000, 2));
        assert!(!format.is_bit_perfect_for(44_100, 6));
        assert_eq!(format.describe(), "32-bit float");
    }
}
