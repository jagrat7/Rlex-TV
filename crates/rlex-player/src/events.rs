//! What mpv says happened, kept in [`Status`].

use super::*;

impl Shared {
    pub(crate) fn listen(&self, api: &Api, mpv: Handle) {
        let (mut seeking, mut buffering) = (true, false);
        let mut seeks = Seeks::default();
        // How the file codes brightness, its peak, and whether `AS_CODED` applies.
        let (mut coded, mut peak, mut as_coded) = (String::new(), None, false);
        let (mut video_width, mut video_height) = (0, 0);
        let mut video_codec = String::new();
        let mut video_hwdec = None;
        let mut report = Instant::now();
        loop {
            // SAFETY: only this thread waits for events. An event and what it
            // points at stay valid until the next wait.
            let event = unsafe { &*(api.wait_event)(mpv.0, -1.0) };
            let before = self.status.lock().unwrap().clone();
            let mut now = before.clone();
            match event.id {
                EVENT_SHUTDOWN => break,
                EVENT_LOG_MESSAGE => {
                    // SAFETY: this event's data is an `mpv_event_log_message`, whose
                    // strings are valid until the next wait.
                    let (prefix, text) = unsafe {
                        let message = &*(event.data as *const LogMessage);
                        (string(message.prefix), string(message.text))
                    };
                    log::warn!("mpv {prefix}: {}", text.trim_end());
                }
                // Not `video-out-params`: mpv 0.37 doesn't update it for this.
                EVENT_COMMAND_REPLY if event.userdata == FILTER_SET => as_coded = event.error >= 0,
                EVENT_COMMAND_REPLY if event.userdata >= SEEK_ID_BASE => {
                    seeks.replied(event.userdata, event.error >= 0);
                }
                EVENT_SEEK => {
                    seeking = true;
                    seeks.started();
                }
                EVENT_PLAYBACK_RESTART => {
                    seeking = false;
                    seeks.restarted();
                    // Its own event can come later, and until then the position
                    // would be where the seek started.
                    if let Ok(at) = property(api, mpv, c"time-pos").parse() {
                        now.position = at;
                    }
                }
                EVENT_END_FILE => {
                    // SAFETY: this event's data is an `mpv_event_end_file`.
                    let end = unsafe { &*(event.data as *const EndFile) };
                    match end.reason {
                        END_EOF => now.ended = Some(Ok(())),
                        END_ERROR => now.ended = Some(Err(reason(api, end.error))),
                        // Stopped by Rlex, or a playlist that led elsewhere.
                        _ => {}
                    }
                }
                EVENT_PROPERTY_CHANGE => {
                    // SAFETY: this event's data is an `mpv_event_property`.
                    let property = unsafe { &*(event.data as *const Property) };
                    let name = OBSERVED[event.userdata as usize].0;
                    // `None` while mpv has no value, such as before the file opens.
                    let number = || {
                        (property.format == FORMAT_DOUBLE)
                            // SAFETY: a double property's data points at a double.
                            .then(|| unsafe { *(property.data as *const f64) })
                    };
                    let flag = || {
                        (property.format == FORMAT_FLAG)
                            // SAFETY: a flag property's data points at an int.
                            .then(|| unsafe { *(property.data as *const c_int) } != 0)
                    };
                    let integer = || {
                        (property.format == FORMAT_INT64)
                            // SAFETY: an integer property's data points at an i64.
                            .then(|| unsafe { *(property.data as *const i64) })
                    };
                    let text = || {
                        (property.format == FORMAT_STRING)
                            // SAFETY: a string property's data points at a C string.
                            .then(|| unsafe { string(*(property.data as *const *const c_char)) })
                    };
                    match name.to_bytes() {
                        b"time-pos" => now.position = number().unwrap_or(now.position),
                        b"duration" => now.duration = number().unwrap_or(now.duration),
                        b"volume" => now.volume = number().unwrap_or(now.volume),
                        b"pause" => now.paused = flag().unwrap_or(now.paused),
                        b"mute" => now.muted = flag().unwrap_or(now.muted),
                        b"paused-for-cache" => buffering = flag().unwrap_or(false),
                        b"video-params/sig-peak" => peak = number().or(peak),
                        b"video-params/w" => {
                            if let Some(width) = integer().and_then(|v| u32::try_from(v).ok()) {
                                video_width = width;
                            }
                        }
                        b"video-params/h" => {
                            if let Some(height) = integer().and_then(|v| u32::try_from(v).ok()) {
                                video_height = height;
                            }
                        }
                        b"video-format" => {
                            if let Some(codec) = text() {
                                video_codec = codec;
                            }
                        }
                        b"hwdec-current" => {
                            if let Some(hwdec) = text() {
                                video_hwdec = (hwdec != "no" && !hwdec.is_empty()).then_some(hwdec);
                            }
                        }
                        b"video-params/gamma" if property.format == FORMAT_STRING => {
                            let was = Hdr::new(&coded, None).is_some();
                            // SAFETY: a string property's data points at a C string.
                            coded = unsafe { string(*(property.data as *const *const c_char)) };
                            let is = Hdr::new(&coded, None).is_some();
                            if is != was {
                                let filter = if is { AS_CODED } else { "" };
                                // SAFETY: this thread destroys the handle, after this loop.
                                unsafe { api.command(mpv, FILTER_SET, &["vf", "set", filter]) };
                                as_coded = false;
                            }
                        }
                        b"track-list" if property.format == FORMAT_STRING => {
                            // SAFETY: a string property's data points at a C string.
                            let json = unsafe { string(*(property.data as *const *const c_char)) };
                            now.tracks = parse_tracks(&json);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            now.settled = seeks.settled();
            now.video = video_info(video_width, video_height, &video_codec, &video_hwdec);
            now.hdr = Hdr::new(&coded, peak).filter(|_| as_coded);
            if now.hdr != before.hdr {
                self.pictures.set_hdr(now.hdr);
            }
            if log::log_enabled!(log::Level::Debug) && report.elapsed() >= REPORT_EVERY {
                report = Instant::now();
                self.report(api, mpv);
            }
            now.loading = seeking || buffering;
            if now == before {
                continue;
            }
            let within_same_second = Status {
                position: before.position,
                ..now.clone()
            } == before
                && now.position.floor() == before.position.floor();
            *self.status.lock().unwrap() = now;
            if !within_same_second {
                (self.changed)();
            }
        }
    }
}

impl Shared {
    /// Says where pictures were lost, if they were: mpv skips those it can't
    /// decode or draw in time, and the window those it doesn't get to.
    fn report(&self, api: &Api, mpv: Handle) {
        let get = |name| property(api, mpv, name);
        let (tally, size) = self.pictures.tally();
        log::debug!(
            "playback: {} {}x{} {} fps, {}, decoder {}; drawn at {}x{}: {}, not shown: {}, window drawn: {}; \
             since the start, late: {}, not decoded: {}",
            get(c"video-format"),
            get(c"video-params/w"),
            get(c"video-params/h"),
            get(c"container-fps"),
            get(c"video-params/gamma"),
            get(c"hwdec-current"),
            size[0],
            size[1],
            tally.drawn,
            tally.unseen,
            tally.window,
            get(c"frame-drop-count"),
            get(c"decoder-frame-drop-count"),
        );
    }
}

/// A property as text. Only for the thread that destroys the handle.
fn property(api: &Api, mpv: Handle, name: &CStr) -> String {
    // SAFETY: called on the thread that destroys the handle, before it does.
    unsafe {
        let value = (api.get_property_string)(mpv.0, name.as_ptr());
        let text = string(value);
        (api.free)(value.cast());
        text
    }
}

fn reason(api: &Api, code: c_int) -> String {
    match code {
        ERROR_LOADING_FAILED => "it couldn't be opened. The source may be offline.".into(),
        ERROR_NOTHING_TO_PLAY => "it has no picture or sound Rlex can play.".into(),
        ERROR_UNKNOWN_FORMAT => "it isn't a video Rlex can read.".into(),
        _ => api.error(code),
    }
}

fn video_info(width: u32, height: u32, codec: &str, hwdec: &Option<String>) -> Option<VideoInfo> {
    (width > 0 && height > 0).then(|| VideoInfo {
        width,
        height,
        codec: codec.into(),
        hwdec: hwdec.clone(),
    })
}

pub(crate) fn parse_tracks(json: &str) -> Vec<Track> {
    let mut tracks: Vec<Track> = serde_json::from_str(json).unwrap_or_else(|err| {
        log::warn!("mpv track list: {err}");
        Vec::new()
    });
    tracks.retain(|t| t.kind != TrackKind::Other);
    tracks
}
