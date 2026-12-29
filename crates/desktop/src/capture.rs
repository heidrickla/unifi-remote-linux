//! Pictures of the desktop. Only the newest is kept: one the encoder had no time for is
//! worth nothing once the next is there.

use crate::Msg;
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

/// Where pictures may lie.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Memory {
    /// On the graphics card where possible, in main memory otherwise.
    Any,
    /// In main memory, for when the card's cannot be used.
    Main,
}

pub struct Capture {
    pipeline: Option<gst::Pipeline>,
    newest: Newest,
}

#[derive(Clone, Default)]
pub struct Newest {
    slot: Arc<Mutex<Option<gst::Sample>>>,
}

impl Capture {
    /// Starts taking pictures from a PipeWire node. Messages about them carry `number`.
    pub fn start(node: u32, memory: Memory, number: u64, to: Sender<Msg>) -> Result<Self, String> {
        let pipeline = launch(&format!(
            "pipewiresrc path={node} ! appsink name=out sync=false max-buffers=1 drop=true"
        ))?;
        let sink = part::<gst_app::AppSink>(&pipeline, "out")?;
        sink.set_caps(Some(&wanted(memory)));
        let newest = Newest::default();
        let slot = newest.clone();
        let sender = to.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    slot.put(sample, &sender, number);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        report_errors(&pipeline, move |message| {
            let _ = to.send(Msg::CaptureFailed { number, message });
        })?;
        if let Err(error) = pipeline.set_state(gst::State::Playing) {
            stop(&pipeline);
            return Err(error.to_string());
        }
        Ok(Self {
            pipeline: Some(pipeline),
            newest,
        })
    }

    pub fn wayland(newest: Newest) -> Self {
        Self {
            pipeline: None,
            newest,
        }
    }

    pub fn take(&self) -> Option<gst::Sample> {
        self.newest
            .slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(pipeline) = &self.pipeline {
            stop(pipeline);
        }
    }
}

impl Newest {
    pub fn put(&self, sample: gst::Sample, to: &Sender<Msg>, number: u64) {
        let old = self
            .slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(sample);
        if old.is_none() {
            let _ = to.send(Msg::Captured { number });
        }
    }
}

fn wanted(memory: Memory) -> gst::Caps {
    let mut wanted = gst::Caps::new_empty();
    if memory == Memory::Any {
        match card_formats() {
            Ok(formats) => wanted.merge(formats),
            Err(error) => eprintln!("pictures go through main memory: {error}"),
        }
    }
    wanted.merge(
        gst::Caps::builder("video/x-raw")
            .field("format", gst::List::new(["BGRx", "BGRA"]))
            .build(),
    );
    wanted
}

/// The DMA-BUF formats OpenGL can take on this machine. PipeWire has to be told each one.
fn card_formats() -> Result<gst::Caps, String> {
    let pipeline = launch(
        "gltestsrc num-buffers=1 ! glupload name=upload ! \
         video/x-raw(memory:GLMemory),format=RGBA ! fakesink",
    )?;
    let started = pipeline.set_state(gst::State::Paused).is_ok()
        && pipeline.state(gst::ClockTime::from_seconds(5)).0.is_ok();
    let formats = part::<gst::Element>(&pipeline, "upload")?
        .static_pad("sink")
        .map(|pad| pad.query_caps(None));
    stop(&pipeline);
    let formats: gst::Caps = formats
        .filter(|_| started)
        .ok_or("OpenGL does not start")?
        .iter_with_features()
        .filter(|(_, features)| features.contains("memory:DMABuf"))
        .filter_map(|(structure, features)| Some((plain(structure)?, features.to_owned())))
        .collect();
    if formats.is_empty() {
        return Err("OpenGL takes no DMA-BUF".into());
    }
    Ok(formats)
}

/// A DMA-BUF format reduced to 32-bit RGB, the only kind Mutter records.
fn plain(structure: &gst::StructureRef) -> Option<gst::Structure> {
    let all: Vec<String> = match structure.get::<gst::List>("drm-format") {
        Ok(list) => list.iter().filter_map(|v| v.get().ok()).collect(),
        Err(_) => vec![structure.get("drm-format").ok()?],
    };
    let rgb: Vec<String> = all
        .into_iter()
        .filter(|format| format.starts_with("XR24") || format.starts_with("AR24"))
        .collect();
    (!rgb.is_empty()).then(|| {
        gst::Structure::builder("video/x-raw")
            .field("format", "DMA_DRM")
            .field("drm-format", gst::List::new(rgb))
            .build()
    })
}

pub fn launch(description: &str) -> Result<gst::Pipeline, String> {
    gst::parse::launch(description)
        .map_err(|error| error.to_string())?
        .downcast()
        .map_err(|_| "not a pipeline".into())
}

pub fn part<T: IsA<gst::Element>>(pipeline: &gst::Pipeline, name: &str) -> Result<T, String> {
    pipeline
        .by_name(name)
        .and_then(|element| element.downcast().ok())
        .ok_or_else(|| format!("the pipeline has no {name}"))
}

pub fn report_errors(
    pipeline: &gst::Pipeline,
    report: impl Fn(String) + Send + Sync + 'static,
) -> Result<(), String> {
    pipeline
        .bus()
        .ok_or("a pipeline without a bus")?
        .set_sync_handler(move |_, message| {
            if let gst::MessageView::Error(error) = message.view() {
                report(error.error().to_string());
            }
            gst::BusSyncReply::Drop
        });
    Ok(())
}

pub fn stop(pipeline: &gst::Pipeline) {
    if pipeline.set_state(gst::State::Null).is_err() {
        eprintln!("a pipeline did not stop");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_newest_picture_waits_and_wakes_the_reader_once() {
        gst::init().unwrap();
        let (to, from) = std::sync::mpsc::channel();
        let newest = Newest::default();
        let capture = Capture::wayland(newest.clone());
        for n in [1, 2, 3] {
            let buffer = gst::Buffer::from_slice(vec![0u8; n]);
            newest.put(gst::Sample::builder().buffer(&buffer).build(), &to, 9);
        }
        assert!(matches!(from.try_recv(), Ok(Msg::Captured { number: 9 })));
        assert!(from.try_recv().is_err());
        let sample = capture.take().unwrap();
        assert_eq!(sample.buffer().unwrap().size(), 3);
        assert!(capture.take().is_none());
    }
}
