use std::{
    sync::mpsc::{self, Sender},
    thread,
    time::Duration,
};

use cpal::{
    FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};

const RATE: u32 = 16_000;
const MAX_SAMPLES: usize = RATE as usize * 30;

enum Control {
    Finish(Sender<Result<Vec<u8>, String>>),
    Cancel,
}

pub(super) struct Capture {
    control: Sender<Control>,
    samples: Buffer,
}

impl Capture {
    pub fn start() -> Result<Self, String> {
        let (control, stop) = mpsc::channel();
        let (opened, ready) = mpsc::channel();
        thread::spawn(move || {
            let (stream, samples) = match open() {
                Ok(value) => value,
                Err(error) => {
                    let _ = opened.send(Err(error));
                    return;
                }
            };
            if opened.send(Ok(samples.clone())).is_err() {
                return;
            }
            let done = stop.recv_timeout(Duration::from_secs(30));
            drop(stream);
            if let Ok(Control::Finish(reply)) = done {
                let result = samples
                    .lock()
                    .map_err(|_| "The recording could not be read.".into())
                    .and_then(|samples| {
                        samples
                            .as_ref()
                            .ok_or_else(|| "The microphone was disconnected.".into())
                            .and_then(|samples| wav(&samples.output))
                    });
                let _ = reply.send(result);
            }
        });
        let samples = ready
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| "Microphone permission or setup timed out.".to_string())??;
        Ok(Self { control, samples })
    }

    pub fn snapshot(&self) -> Result<Vec<u8>, String> {
        let samples = self
            .samples
            .lock()
            .map_err(|_| "The microphone could not be read.")?;
        let samples = samples.as_ref().ok_or("The microphone was disconnected.")?;
        wav(&samples.output)
    }

    pub fn finish(&self) -> Result<Vec<u8>, String> {
        let (reply, result) = mpsc::channel();
        self.control
            .send(Control::Finish(reply))
            .map_err(|_| "The recording expired.")?;
        result
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| "The recording could not be read.")?
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.control.send(Control::Cancel);
    }
}

struct Samples {
    output: Vec<i16>,
    phase: u32,
    sum: f32,
    count: u32,
}

type Buffer = std::sync::Arc<std::sync::Mutex<Option<Samples>>>;

fn open() -> Result<(Stream, Buffer), String> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or("No default microphone is available.")?;
    let config = device
        .default_input_config()
        .map_err(|_| "The microphone format is unavailable.")?;
    let format = config.sample_format();
    let config: StreamConfig = config.into();
    if config.sample_rate.0 < RATE || config.channels == 0 {
        return Err("The microphone needs to support at least 16 kHz input.".into());
    }
    let samples = Buffer::new(std::sync::Mutex::new(Some(Samples {
        output: Vec::with_capacity(MAX_SAMPLES),
        phase: 0,
        sum: 0.,
        count: 0,
    })));
    let stream = match format {
        SampleFormat::F32 => input::<f32>(&device, &config, &samples),
        SampleFormat::F64 => input::<f64>(&device, &config, &samples),
        SampleFormat::I16 => input::<i16>(&device, &config, &samples),
        SampleFormat::U16 => input::<u16>(&device, &config, &samples),
        SampleFormat::I32 => input::<i32>(&device, &config, &samples),
        SampleFormat::I24 => input::<cpal::I24>(&device, &config, &samples),
        _ => return Err("The microphone uses an unsupported format.".into()),
    }
    .map_err(|_| "Could not open the microphone. Check system permissions.")?;
    stream
        .play()
        .map_err(|_| "Could not start the microphone. Check system permissions.")?;
    Ok((stream, samples))
}

fn input<T: SizedSample>(
    device: &cpal::Device,
    config: &StreamConfig,
    buffer: &Buffer,
) -> Result<Stream, cpal::BuildStreamError>
where
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels);
    let source_rate = config.sample_rate.0;
    let samples = buffer.clone();
    let failed = buffer.clone();
    device.build_input_stream(
        config,
        move |input: &[T], _| {
            let Ok(mut buffer) = samples.lock() else {
                return;
            };
            let Some(samples) = buffer.as_mut() else {
                return;
            };
            for frame in input.chunks_exact(channels) {
                if samples.output.len() == MAX_SAMPLES {
                    break;
                }
                let mono =
                    frame.iter().copied().map(f32::from_sample).sum::<f32>() / channels as f32;
                samples.sum += mono;
                samples.count += 1;
                samples.phase += RATE;
                if samples.phase >= source_rate {
                    samples
                        .output
                        .push(i16::from_sample(samples.sum / samples.count as f32));
                    samples.phase -= source_rate;
                    samples.sum = 0.;
                    samples.count = 0;
                }
            }
        },
        move |_| {
            if let Ok(mut buffer) = failed.lock() {
                *buffer = None;
            }
        },
        None,
    )
}

fn wav(samples: &[i16]) -> Result<Vec<u8>, String> {
    if samples.len() < RATE as usize / 10 {
        return Err("Record at least a short word.".into());
    }
    let size = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + size as usize);
    wav.extend(b"RIFF");
    wav.extend((size + 36).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data");
    wav.extend(size.to_le_bytes());
    for &sample in samples {
        wav.extend(sample.to_le_bytes());
    }
    Ok(wav)
}
