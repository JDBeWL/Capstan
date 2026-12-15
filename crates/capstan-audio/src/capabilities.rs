//! Stereo WASAPI exclusive formats reported by the driver. Never starts a stream.
#[derive(Debug, Clone, Default)]
pub struct Capabilities {
    pub name: String,
    pub formats: Vec<(u32, Vec<&'static str>)>,
}

impl Capabilities {
    pub fn carrier(&self, rate: u32) -> bool {
        self.formats.iter().any(|(hz, bits)| {
            *hz == rate && bits.iter().any(|v| matches!(*v, "24" | "24/32" | "32"))
        })
    }

    pub fn pcm_target(&self, source: u32) -> u32 {
        let mut hz = source;
        while hz >= 44100 {
            let alt = if hz.is_multiple_of(44100) {
                hz / 44100 * 48000
            } else {
                hz / 48000 * 44100
            };
            for candidate in [hz, alt] {
                if self.formats.iter().any(|(r, _)| *r == candidate) {
                    return candidate;
                }
            }
            hz /= 2;
        }
        source
    }
}

#[cfg(windows)]
pub fn probe(id: &str) -> Option<Capabilities> {
    use wasapi::{DeviceEnumerator, Direction, SampleType, WaveFormat};
    let endpoint = id.split_once(':').map_or(id, |(_, tail)| tail).to_owned();
    // Isolate COM from the UI executor and cpal's STA.
    std::thread::Builder::new()
        .name("exclusive-probe".into())
        .spawn(move || {
            wasapi::initialize_mta().ok().ok()?;
            let devices = DeviceEnumerator::new()
                .ok()?
                .get_device_collection(Direction::Render)
                .ok()?;
            let device = devices
                .into_iter()
                .flatten()
                .find(|d| d.get_id().is_ok_and(|v| v == endpoint))?;
            let client = device.get_iaudioclient().ok()?;
            let mut result = Capabilities {
                name: device.get_friendlyname().ok()?,
                formats: Vec::new(),
            };
            for rate in [
                16000, 22050, 24000, 32000, 44100, 48000, 88200, 96000, 176400, 192000, 352800,
                384000, 705600, 768000, 1411200, 1536000,
            ] {
                let mut depths = Vec::new();
                for (bits, valid, label) in [
                    (16, 16, "16"),
                    (24, 24, "24"),
                    (32, 24, "24/32"),
                    (32, 32, "32"),
                    (32, 32, "Float32"),
                ] {
                    let ty = if label == "Float32" {
                        SampleType::Float
                    } else {
                        SampleType::Int
                    };
                    let format = WaveFormat::new(bits, valid, ty, rate, 2, None);
                    if let Ok(a) = client.is_supported_exclusive_with_quirks(&format)
                        && a.get_samplespersec() == rate as u32
                        && a.get_nchannels() == 2
                        && a.get_bitspersample() as usize == bits
                        && a.get_subformat().ok() == Some(ty)
                        && (a.get_validbitspersample() as usize == valid
                            || (valid == bits && a.get_validbitspersample() == 0))
                    {
                        depths.push(label);
                    }
                }
                if !depths.is_empty() {
                    result.formats.push((rate as u32, depths));
                }
            }
            (!result.formats.is_empty()).then_some(result)
        })
        .ok()?
        .join()
        .ok()?
}

#[cfg(not(windows))]
pub fn probe(_: &str) -> Option<Capabilities> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    #[ignore = "queries attached physical devices"]
    fn report_exclusive_devices() {
        for device in crate::device::enumerate_output_devices() {
            println!("{} {:?}", device.name, probe(&device.id));
        }
    }

    #[test]
    fn nicehck_stereo_rates() {
        let mut caps = Capabilities {
            name: String::new(),
            formats: [44100, 48000, 96000, 192000, 384000]
                .map(|r| (r, vec!["16", "24", "32"]))
                .into(),
        };
        for (input, expected) in [
            (88200, 96000),
            (176400, 192000),
            (352800, 384000),
            (705600, 384000),
        ] {
            assert_eq!(caps.pcm_target(input), expected);
            assert!(!caps.carrier(input));
        }
        caps.formats.push((176400, vec!["16", "Float32"]));
        assert_eq!(caps.pcm_target(176400), 176400);
        assert!(!caps.carrier(176400));
        caps.formats.push((352800, vec!["24/32"]));
        assert!(caps.carrier(352800));
    }
}
