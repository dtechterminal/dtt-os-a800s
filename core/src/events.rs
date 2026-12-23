//! Events WebSocket, API.md §5: the message envelope, the state sections (also the body of
//! `GET /api/v1/status`), the event kinds, the server's replay ring buffer and the client's
//! resume cursor.
//!
//! Tolerance rules (§1): unknown fields are ignored, unknown message types and event kinds
//! parse as `Unknown`, and enum-like values inside sections are kept as strings so a new value
//! never breaks a client.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::encoding::random_id;

/// WebSocket subprotocol.
pub const SUBPROTOCOL: &str = "dtt-events.v1";
/// Messages the server keeps for resume.
pub const RING_CAPACITY: usize = 256;
/// The server sends a heartbeat after this long without other messages.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
/// The client treats this long without any message as a dead connection.
pub const LIVENESS_TIMEOUT: Duration = Duration::from_secs(40);

/// Close codes (§5).
pub mod close_code {
    /// Camera shutting down or rebooting.
    pub const SHUTDOWN: u16 = 4000;
    /// Replaced by a newer connection of the same client.
    pub const REPLACED: u16 = 4001;
    /// Key or session revoked.
    pub const REVOKED: u16 = 4002;
    /// The client fell too far behind.
    pub const TOO_SLOW: u16 = 4003;
    /// camweb restarting.
    pub const GOING_AWAY: u16 = 1001;
    /// Policy violation (10 client text frames).
    pub const POLICY: u16 = 1008;
}

/// Reconnect delay after `attempt` consecutive failures (0-based): 1, 2, 4, 8, then 15 s.
pub fn reconnect_delay(attempt: u32) -> Duration {
    Duration::from_secs(match attempt {
        0..=3 => 1 << attempt,
        _ => 15,
    })
}

/// `type` of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum MessageType {
    /// Full state, first message of a fresh connection.
    Snapshot,
    /// First message of a successful resume.
    Resumed,
    /// Changed sections.
    State,
    /// Something happened.
    Event,
    /// Keep-alive with the current `seq`.
    Heartbeat,
    /// A performance live sample (API.md §17.2): not numbered, never replayed, only on
    /// connections that asked for `performance=1`. `seq` is the current one, as in
    /// `heartbeat`.
    Performance,
    /// A type this client does not know.
    #[serde(other)]
    Unknown,
}

/// One message (one text frame).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Message type.
    #[serde(rename = "type")]
    pub msg_type: MessageType,
    /// Stream id (random per camweb start).
    pub stream: String,
    /// Sequence number (see §5.1 for what it means per type).
    pub seq: u64,
    /// Instant, RFC 3339.
    pub time: String,
    /// `snapshot`/`state`: a [`Status`]; `event`: an [`Event`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// `resumed`: number of replayed messages that follow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<u64>,
    /// `snapshot`: true when events may have been missed (read the history).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost: Option<bool>,
}

impl Message {
    /// Parses a text frame.
    pub fn parse(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }

    /// Serialises to a text frame.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("message serialises")
    }

    /// The sections of a `snapshot` or `state` message.
    pub fn status(&self) -> Option<Result<Status, serde_json::Error>> {
        match self.msg_type {
            MessageType::Snapshot | MessageType::State => {
                self.data.as_ref().map(Status::deserialize)
            }
            _ => None,
        }
    }

    /// The live sample of a `performance` message (API.md §17.2).
    pub fn performance(&self) -> Option<Result<crate::performance::LiveSample, serde_json::Error>> {
        match self.msg_type {
            MessageType::Performance => self
                .data
                .as_ref()
                .map(crate::performance::LiveSample::deserialize),
            _ => None,
        }
    }

    /// The event of an `event` message.
    pub fn event(&self) -> Option<Result<Event, serde_json::Error>> {
        match self.msg_type {
            MessageType::Event => self.data.as_ref().map(Event::deserialize),
            _ => None,
        }
    }
}

/// Declares a state section: every field optional, omitted when `None`.
macro_rules! section {
    ($(#[$m:meta])* $name:ident { $($(#[$fm:meta])* $field:ident : $ty:ty),* $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
        #[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
        pub struct $name {
            $(
                $(#[$fm])*
                #[serde(default, skip_serializing_if = "Option::is_none")]
                pub $field: Option<$ty>,
            )*
        }
    };
}

section!(
    /// The full or partial state (§5.2). In a `state` message each present section replaces the
    /// whole section.
    Status {
        /// `device`.
        device: DeviceSection,
        /// `recording`.
        recording: RecordingSection,
        /// `cameras`.
        cameras: CamerasSection,
        /// `sd`.
        sd: SdSection,
        /// `gps`.
        gps: GpsSection,
        /// `thermal`.
        thermal: ThermalSection,
        /// `power`.
        power: PowerSection,
        /// `wifi`.
        wifi: WifiSection,
        /// `activity`.
        activity: ActivitySection,
        /// `update`.
        update: UpdateSection,
        /// `performance` (API.md §17.1).
        performance: PerformanceSection,
    }
);

impl Status {
    /// Applies a `state` message: each section present in `changed` replaces the old one.
    pub fn apply(&mut self, changed: Status) {
        macro_rules! take {
            ($($f:ident),*) => { $( if changed.$f.is_some() { self.$f = changed.$f; } )* };
        }
        take!(
            device,
            recording,
            cameras,
            sd,
            gps,
            thermal,
            power,
            wifi,
            activity,
            update,
            performance
        );
    }
}

section!(
    /// `device` section.
    DeviceSection {
        /// 16 hex.
        camera_id: String,
        /// `A800S`.
        model: String,
        /// OS version.
        os_version: String,
        /// e.g. `1.0`.
        api_revision: String,
        /// Seconds since boot.
        uptime_s: u64,
        /// Camera time, RFC 3339.
        time: String,
        /// False until set by phone, GPS or NTP.
        time_valid: bool,
        /// `unset`/`phone`/`gps`/`ntp`.
        time_source: String,
        /// Time-zone offset.
        utc_offset_s: i64,
        /// Current epoch.
        epoch: String,
        /// The country the phone last gave with the time (ISO 3166-1 alpha-2); `""` before any.
        country: String,
    }
);

section!(
    /// `recording` section.
    RecordingSection {
        /// `recording`/`stopped`/`starting`/`error`/`unknown`.
        state: String,
        /// `normal`/`parking`/`lapse`.
        mode: String,
        /// Audio on.
        audio: bool,
        /// Instant recording started.
        since: String,
        /// An event or marked clip is being written.
        event_active: bool,
    }
);

section!(
    /// `cameras` section.
    CamerasSection {
        /// Front camera.
        front: CameraSection,
        /// Rear camera.
        rear: CameraSection,
    }
);

section!(
    /// One camera in `cameras`.
    CameraSection {
        /// `ok`/`absent`/`no_signal`/`error`.
        state: String,
        /// e.g. `3840x2160`.
        resolution: String,
        /// Frames per second.
        fps: f64,
        /// e.g. `h265`.
        codec: String,
    }
);

section!(
    /// `sd` section.
    SdSection {
        /// `ok`/`missing`/`error`/`full`/`formatting`/`slow`/`needs_format`.
        state: String,
        /// Card size.
        total_bytes: u64,
        /// Free space.
        free_bytes: u64,
        /// Space held by protected clips.
        protected_bytes: u64,
        /// Recent p95 write latency.
        write_latency_ms: f64,
        /// The loop can still free space.
        loop_ok: bool,
    }
);

section!(
    /// `gps` section. Position fields are omitted without a fix.
    GpsSection {
        /// `none`/`2d`/`3d`.
        fix: String,
        /// Satellites in use.
        satellites: u32,
        /// Latitude.
        lat: f64,
        /// Longitude.
        lon: f64,
        /// Speed.
        speed_mps: f64,
        /// Heading.
        heading_deg: f64,
        /// Horizontal dilution of precision.
        hdop: f64,
    }
);

section!(
    /// `thermal` section.
    ThermalSection {
        /// Heat step 0–3.
        step: u8,
        /// `normal`/`warm`/`hot`/`critical`.
        step_name: String,
        /// SoC temperature.
        soc_c: f64,
        /// Battery temperature.
        battery_c: f64,
        /// Active heat actions.
        actions: Vec<String>,
    }
);

section!(
    /// `power` section.
    PowerSection {
        /// `acc`/`usb`/`battery`.
        source: String,
        /// Ignition on.
        acc: bool,
        /// Parking mode.
        parking: bool,
        /// Battery.
        battery: BatterySection,
        /// Seconds until a pending shutdown.
        shutdown_in_s: u64,
    }
);

section!(
    /// `power.battery`.
    BatterySection {
        /// Millivolts.
        mv: u32,
        /// Charging.
        charging: bool,
        /// Charge percentage.
        pct: f64,
    }
);

section!(
    /// `wifi` section.
    WifiSection {
        /// `hotspot`/`home`/`pairing`/`off`.
        mode: String,
        /// `5ghz`/`2.4ghz`.
        band: String,
        /// Channel.
        channel: u32,
        /// Stations on the hotspot.
        clients: u32,
        /// Home Wi-Fi.
        home: HomeWifiSection,
    }
);

section!(
    /// `wifi.home`.
    HomeWifiSection {
        /// Configured.
        configured: bool,
        /// Connected.
        connected: bool,
        /// SSID.
        ssid: String,
    }
);

section!(
    /// `activity` section.
    ActivitySection {
        /// Live viewers.
        live_viewers: u32,
        /// Downloads running.
        downloads: u32,
        /// Downloads paused for SD latency.
        downloads_throttled: bool,
        /// Event connections.
        event_clients: u32,
    }
);

section!(
    /// `update` section.
    UpdateSection {
        /// §11 state.
        state: String,
        /// Version.
        version: String,
        /// Progress.
        progress_pct: f64,
    }
);

section!(
    /// `performance` section (API.md §17.1). Changes when the mode, the test state, the GPS or
    /// accelerometer quality bucket or the lap session changes; live values go in
    /// [`crate::performance::LiveSample`] instead.
    PerformanceSection {
        /// `inactive` (nothing holds performance mode: GPS at its default rate, no samples),
        /// `idle`, `waiting` (a test is armed but its start condition is not met), `armed`
        /// (ready: the test starts on the next start condition), `running`, `done`.
        state: String,
        /// While `waiting`: `stop`, `slow_down`, `speed_up`, `gps` or `accel_axis`.
        waiting_for: String,
        /// The current test setup.
        test: crate::performance::TestSetup,
        /// GPS quality.
        gps: PerfGpsSection,
        /// Accelerometer.
        accel: PerfAccelSection,
        /// Lap timing.
        lap: PerfLapSection,
        /// The newest saved result.
        last_result_id: String,
    }
);

section!(
    /// `performance.gps`.
    PerfGpsSection {
        /// Measured fix rate, rounded to 0.5 Hz.
        rate_hz: f64,
        /// `none`/`2d`/`3d`.
        fix: String,
        /// Satellites in use.
        satellites: u32,
        /// `good`, `fair`, `poor` or `none` (§17.4).
        quality: String,
        /// Constellation setting (§17.7): `chip` (the chip's own, not changed) or a mode name.
        mode: String,
        /// Satellites used per system.
        used: PerfSatSystems,
    }
);

section!(
    /// `performance.gps.used`: satellites used per system.
    PerfSatSystems {
        /// GPS.
        gps: u32,
        /// GLONASS.
        glonass: u32,
        /// Galileo.
        galileo: u32,
        /// BeiDou.
        bds: u32,
    }
);

section!(
    /// `performance.accel`.
    PerfAccelSection {
        /// `absent`, `calibrating` (needs the car standing still), `ready`.
        state: String,
        /// Full scale, ±g.
        range_g: f64,
        /// Output data rate.
        rate_hz: f64,
        /// The forward axis has been learned from GPS (needed for `trigger: accel`).
        axis_learned: bool,
    }
);

section!(
    /// `performance.lap`.
    PerfLapSection {
        /// `off`, `waiting` (session started, before the first crossing), `timing`.
        state: String,
        /// The start/finish line, when set.
        line: crate::performance::LapLine,
        /// Completed laps in this session.
        laps: u32,
        /// Last completed lap.
        last_lap_s: f64,
        /// Best lap of this session.
        best_lap_s: f64,
        /// The lap the running delta compares with.
        reference_lap_s: f64,
        /// `session_best` or `result` (a lap of a saved session).
        reference: String,
    }
);

/// An event (§5.3): the optional history id plus the kind-specific fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Event {
    /// Set for events stored in history (§5.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_id: Option<u64>,
    /// Kind and data.
    #[serde(flatten)]
    pub kind: EventKind,
}

/// Event kinds (§5.3). Enum-like values are strings; unknown kinds are [`EventKind::Unknown`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum EventKind {
    /// G-sensor trigger.
    Gsensor {
        /// Peak acceleration in g.
        g_peak: f64,
        /// While parked.
        #[serde(default)]
        parking: bool,
        /// Protected clips.
        #[serde(default)]
        clip_ids: Vec<String>,
    },
    /// A marked moment's post-window was written.
    MomentMarked {
        /// Moment id.
        moment_id: u64,
        /// Final clip ids.
        #[serde(default)]
        clip_ids: Vec<String>,
    },
    /// Clips moved back to `Normal`.
    NotEvent {
        /// Old clip id → new clip id.
        #[serde(default)]
        moved: HashMap<String, String>,
    },
    /// An Event, marked or Photo clip was saved.
    ClipSaved {
        /// Clip id.
        clip_id: String,
        /// Category folder.
        category: String,
    },
    /// Storage warning.
    Storage {
        /// `warning`/`critical`.
        level: String,
        /// `low_space`/`slow_writes`/`write_error`/`card_removed`/`needs_format`/`events_overwritten`.
        reason: String,
        /// Free space.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        free_bytes: Option<u64>,
    },
    /// Heat step change.
    Heat {
        /// New step.
        step: u8,
        /// Previous step.
        previous_step: u8,
        /// Actions now active.
        #[serde(default)]
        actions: Vec<String>,
    },
    /// Power change.
    Power {
        /// `acc_on`/`acc_off`/`parking_start`/`parking_end`/`battery_low`/`shutdown_pending`.
        change: String,
        /// Seconds until parking mode.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parking_in_s: Option<u64>,
        /// Seconds until shutdown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shutdown_in_s: Option<u64>,
    },
    /// Recorder error.
    RecordingError {
        /// Message.
        message: String,
    },
    /// Client paired or revoked.
    Client {
        /// `paired`/`revoked`.
        change: String,
        /// Key id.
        kid: String,
        /// Client name.
        name: String,
        /// `phone`/`browser`.
        client_kind: String,
    },
    /// The epoch changed: re-sign with the new one.
    EpochChanged {
        /// New epoch.
        epoch: String,
        /// `clock_set`/`clock_jump`.
        reason: String,
    },
    /// Update progress.
    Update {
        /// §11 state.
        state: String,
        /// Version.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        /// Failure code.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    /// A performance result was saved (API.md §17.6).
    PerformanceResult {
        /// Result id.
        result_id: String,
        /// `accel`, `decel` or `lap`.
        result_kind: String,
        /// Test time or best lap.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time_s: Option<f64>,
        /// `good`, `fair` or `poor`.
        quality: String,
    },
    /// A kind this client does not know.
    #[serde(other)]
    Unknown,
}

/// Parses `stream=<16 hex>&since=<seq>` from an events URL query.
pub fn parse_resume_query(raw_query: &str) -> Option<(String, u64)> {
    let mut stream = None;
    let mut since = None;
    for piece in raw_query.split('&') {
        match piece.split_once('=') {
            Some(("stream", v)) if crate::encoding::is_lower_hex(v, 16) => stream = Some(v),
            Some(("since", v)) => since = v.parse().ok(),
            _ => {}
        }
    }
    Some((stream?.to_owned(), since?))
}

/// Server side: numbers `state` and `event` messages, keeps the last 256 for resume, and builds
/// the first messages of a connection.
#[derive(Debug)]
pub struct EventStream {
    stream: String,
    last_seq: u64,
    ring: VecDeque<(u64, String)>,
    capacity: usize,
}

impl EventStream {
    /// A stream with a random id (call once per camweb start).
    pub fn new() -> Self {
        Self::with_id(random_id(), RING_CAPACITY)
    }

    /// A stream with a given id and ring size (tests).
    pub fn with_id(stream: String, capacity: usize) -> Self {
        Self {
            stream,
            last_seq: 0,
            ring: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    /// Stream id.
    pub fn stream_id(&self) -> &str {
        &self.stream
    }

    /// Last sequence number used (0 before the first message).
    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    fn message(&self, msg_type: MessageType, seq: u64, time: &str, data: Option<Value>) -> Message {
        Message {
            msg_type,
            stream: self.stream.clone(),
            seq,
            time: time.to_owned(),
            data,
            replay: None,
            lost: None,
        }
    }

    fn push(&mut self, msg_type: MessageType, time: &str, data: Value) -> String {
        self.last_seq += 1;
        let text = self
            .message(msg_type, self.last_seq, time, Some(data))
            .to_json();
        if self.ring.len() == self.capacity {
            self.ring.pop_front();
        }
        self.ring.push_back((self.last_seq, text.clone()));
        text
    }

    /// Numbers and records a `state` message with the changed sections; returns the frame to
    /// broadcast.
    pub fn push_state(&mut self, time: &str, changed: &Status) -> String {
        let data = serde_json::to_value(changed).expect("status serialises");
        self.push(MessageType::State, time, data)
    }

    /// Numbers and records an `event` message; returns the frame to broadcast.
    pub fn push_event(&mut self, time: &str, event: &Event) -> String {
        let data = serde_json::to_value(event).expect("event serialises");
        self.push(MessageType::Event, time, data)
    }

    /// A `heartbeat` frame with the current `seq`.
    pub fn heartbeat(&self, time: &str) -> String {
        self.message(MessageType::Heartbeat, self.last_seq, time, None)
            .to_json()
    }

    /// A `performance` frame (API.md §17.2): not numbered, not kept for resume; `seq` is the
    /// current one.
    pub fn performance(&self, time: &str, sample: &crate::performance::LiveSample) -> String {
        let data = serde_json::to_value(sample).expect("sample serialises");
        self.message(MessageType::Performance, self.last_seq, time, Some(data))
            .to_json()
    }

    /// A `snapshot` frame: the full state, `seq` = last sequence number it includes.
    pub fn snapshot(&self, time: &str, full: &Status, lost: bool) -> String {
        let data = serde_json::to_value(full).expect("status serialises");
        let mut m = self.message(MessageType::Snapshot, self.last_seq, time, Some(data));
        m.lost = lost.then_some(true);
        m.to_json()
    }

    /// The first frames of a new connection. With `resume = Some((stream, since))` and a
    /// matching stream whose ring still holds `since + 1` (or `since` is current), this is
    /// `resumed` plus the replayed frames; otherwise a `snapshot`, with `lost: true` when a
    /// resume was asked for but is impossible.
    pub fn connect(
        &self,
        resume: Option<(&str, u64)>,
        time: &str,
        full: impl FnOnce() -> Status,
    ) -> Vec<String> {
        if let Some((stream, since)) = resume {
            let first = self.ring.front().map_or(self.last_seq + 1, |(s, _)| *s);
            if stream == self.stream && since <= self.last_seq && since + 1 >= first {
                let replay: Vec<String> = self
                    .ring
                    .iter()
                    .filter(|(s, _)| *s > since)
                    .map(|(_, t)| t.clone())
                    .collect();
                let mut head = self.message(MessageType::Resumed, since, time, None);
                head.replay = Some(replay.len() as u64);
                let mut out = vec![head.to_json()];
                out.extend(replay);
                return out;
            }
            return vec![self.snapshot(time, &full(), true)];
        }
        vec![self.snapshot(time, &full(), false)]
    }
}

impl Default for EventStream {
    fn default() -> Self {
        Self::new()
    }
}

/// What the client should do with a message, from [`ResumeCursor::on_message`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum CursorStep {
    /// Replace the whole state; if `lost`, read `GET /api/v1/events/history`.
    Snapshot {
        /// Events may have been missed.
        lost: bool,
    },
    /// Resume accepted; `replay` messages follow.
    Resumed {
        /// Messages that follow.
        replay: u64,
    },
    /// Apply this `state`/`event` message.
    Apply,
    /// Already seen (a replay overlap): skip it.
    Duplicate,
    /// A sequence gap or a foreign stream: reconnect with [`ResumeCursor::query`].
    Gap,
    /// Heartbeat; `behind` means messages were missed: reconnect with resume.
    Heartbeat {
        /// The server's `seq` is ahead of ours.
        behind: bool,
    },
    /// A live Performance sample (API.md §17.2, `type: performance`): show it. It takes no
    /// sequence number, so the cursor does not move.
    Sample,
    /// Unknown message type, or a sample from another stream: ignore it.
    Ignore,
}

/// Client side: tracks the stream id and the last `seq` applied, and builds the resume query.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ResumeCursor {
    /// Stream id of the last snapshot.
    pub stream: Option<String>,
    /// Last sequence number applied.
    pub last_seq: Option<u64>,
}

impl ResumeCursor {
    /// `stream=…&since=…` for the next connection, if a snapshot was seen.
    pub fn query(&self) -> Option<String> {
        Some(format!(
            "since={}&stream={}",
            self.last_seq?,
            self.stream.as_deref()?
        ))
    }

    /// Advances the cursor with a received message and says what to do with it.
    pub fn on_message(&mut self, msg: &Message) -> CursorStep {
        let same_stream = self.stream.as_deref() == Some(msg.stream.as_str());
        match msg.msg_type {
            MessageType::Snapshot => {
                self.stream = Some(msg.stream.clone());
                self.last_seq = Some(msg.seq);
                CursorStep::Snapshot {
                    lost: msg.lost.unwrap_or(false),
                }
            }
            MessageType::Resumed => {
                if !same_stream || self.last_seq.is_some_and(|l| msg.seq > l) {
                    return CursorStep::Gap;
                }
                self.last_seq = Some(msg.seq);
                CursorStep::Resumed {
                    replay: msg.replay.unwrap_or(0),
                }
            }
            MessageType::State | MessageType::Event => match self.last_seq {
                Some(last) if same_stream && msg.seq <= last => CursorStep::Duplicate,
                Some(last) if same_stream && msg.seq == last + 1 => {
                    self.last_seq = Some(msg.seq);
                    CursorStep::Apply
                }
                _ => CursorStep::Gap,
            },
            MessageType::Heartbeat => CursorStep::Heartbeat {
                behind: !same_stream || self.last_seq.is_none_or(|l| msg.seq > l),
            },
            // Display only and never replayed: shown when it comes from the stream we follow.
            MessageType::Performance if same_stream => CursorStep::Sample,
            MessageType::Performance | MessageType::Unknown => CursorStep::Ignore,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff() {
        let v: Vec<u64> = (0..7).map(|a| reconnect_delay(a).as_secs()).collect();
        assert_eq!(v, [1, 2, 4, 8, 15, 15, 15]);
    }

    #[test]
    fn unknown_kind_and_type() {
        let e: Event = serde_json::from_str(r#"{"kind":"future_thing","x":1}"#).unwrap();
        assert_eq!(e.kind, EventKind::Unknown);
        let m = Message::parse(r#"{"type":"later","stream":"s","seq":1,"time":"t"}"#).unwrap();
        assert_eq!(m.msg_type, MessageType::Unknown);
    }

    #[test]
    fn performance_frames_are_not_numbered() {
        let mut s = EventStream::with_id("9b4016925a383755".into(), 4);
        let a = s.push_event(
            "t",
            &Event {
                history_id: None,
                kind: EventKind::Unknown,
            },
        );
        let sample = crate::performance::LiveSample {
            speed_mps: 12.5,
            ..Default::default()
        };
        let p = Message::parse(&s.performance("t", &sample)).unwrap();
        assert_eq!(p.msg_type, MessageType::Performance);
        assert_eq!(p.seq, 1);
        assert_eq!(p.performance().unwrap().unwrap().speed_mps, 12.5);
        let mut c = ResumeCursor::default();
        c.on_message(&Message::parse(&s.snapshot("t", &Status::default(), false)).unwrap());
        // A47: the sample is shown, and it does not move the cursor.
        assert_eq!(c.on_message(&p), CursorStep::Sample);
        assert_eq!(c.last_seq, Some(1));
        // From another stream (a stale socket): ignored.
        let other = Message {
            stream: "0000000000000000".into(),
            ..p.clone()
        };
        assert_eq!(c.on_message(&other), CursorStep::Ignore);
        assert_eq!(c.last_seq, Some(1));
        // Resume replays only numbered messages.
        let r = s.connect(Some(("9b4016925a383755", 0)), "t", Status::default);
        assert_eq!(r.len(), 2);
        assert_eq!(r[1], a);
    }

    #[test]
    fn resume_query_round_trip() {
        let q = ResumeCursor {
            stream: Some("9b4016925a383755".into()),
            last_seq: Some(42),
        }
        .query()
        .unwrap();
        assert_eq!(
            parse_resume_query(&q),
            Some(("9b4016925a383755".into(), 42))
        );
    }
}
