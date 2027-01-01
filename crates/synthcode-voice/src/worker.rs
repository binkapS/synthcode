//! Dedicated background TTS streaming worker thread with instant barge-in cancellation.

use crate::{BargeInController, PcmChunk, TtsEngine, VoiceError, VoiceSpec};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

pub enum WorkerRequest {
    Speak {
        queued_gen: u64,
        text: String,
        voice: VoiceSpec,
    },
    Shutdown,
}

pub enum WorkerEvent {
    Started { generation: u64, text: String },
    Chunk { generation: u64, chunk: PcmChunk },
    Finished { generation: u64 },
    Cancelled { generation: u64 },
    Error { generation: u64, message: String },
}

/// Owns a dedicated OS thread driving any `TtsEngine` without blocking async or UI loops.
pub struct TtsWorker {
    tx: Sender<WorkerRequest>,
    pub events: Receiver<WorkerEvent>,
    barge_in: BargeInController,
    handle: Option<JoinHandle<()>>,
}

impl TtsWorker {
    pub fn spawn(engine: Box<dyn TtsEngine>, barge_in: BargeInController) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<WorkerRequest>();
        let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvent>();
        let ctrl = barge_in.clone();

        let handle = thread::Builder::new()
            .name("synthcode-tts".to_string())
            .spawn(move || {
                while let Ok(req) = req_rx.recv() {
                    match req {
                        WorkerRequest::Shutdown => break,
                        WorkerRequest::Speak {
                            queued_gen,
                            text,
                            voice,
                        } => {
                            // Drop stale utterances queued before an interrupt/barge-in.
                            if queued_gen < ctrl.current_generation() {
                                continue;
                            }
                            let (generation, cancel) = ctrl.begin_utterance();
                            let _ = evt_tx.send(WorkerEvent::Started {
                                generation,
                                text: text.clone(),
                            });
                            let res =
                                engine.synthesize_stream(&text, &voice, &cancel, &mut |chunk| {
                                    let _ = evt_tx.send(WorkerEvent::Chunk { generation, chunk });
                                    Ok(())
                                });
                            match res {
                                Ok(()) => {
                                    let _ = evt_tx.send(WorkerEvent::Finished { generation });
                                }
                                Err(VoiceError::Cancelled) => {
                                    let _ = evt_tx.send(WorkerEvent::Cancelled { generation });
                                }
                                Err(e) => {
                                    let _ = evt_tx.send(WorkerEvent::Error {
                                        generation,
                                        message: e.to_string(),
                                    });
                                }
                            }
                        }
                    }
                }
            })
            .expect("failed to spawn synthcode-tts worker thread");

        Self {
            tx: req_tx,
            events: evt_rx,
            barge_in,
            handle: Some(handle),
        }
    }

    pub fn speak(&self, text: impl Into<String>, voice: VoiceSpec) {
        let _ = self.tx.send(WorkerRequest::Speak {
            queued_gen: self.barge_in.current_generation(),
            text: text.into(),
            voice,
        });
    }

    pub fn interrupt(&self) {
        self.barge_in.interrupt();
    }

    pub fn shutdown(mut self) {
        self.barge_in.interrupt();
        let _ = self.tx.send(WorkerRequest::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for TtsWorker {
    fn drop(&mut self) {
        self.barge_in.interrupt();
        let _ = self.tx.send(WorkerRequest::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
