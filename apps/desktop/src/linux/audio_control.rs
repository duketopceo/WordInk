//! Mutes, lowers, or pauses other audio while a Linux dictation records,
//! and keeps the computer from idle sleep. Muting uses PipeWire's `wpctl`,
//! or PulseAudio's `pactl`; lowering ramps the default sink's channels with
//! `pactl` (or its one volume with `wpctl`); pausing asks every playing
//! MPRIS player over the session D-Bus. All restore only what they changed.
//! A worker thread does the work so the dictation loop never waits on a
//! slow player or logind.

use std::process::Command;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use zbus::{Connection, OwnedVariant};

use crate::app_settings::RecordingAudioBehavior;
use crate::audio::effect_holds::{Effect, Hold, SessionRequest, next_session_id, serve_sessions};
use crate::audio::idle_sleep::PreventSleep;
use crate::audio::output_ducking;
use crate::audio::output_route;

const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const MPRIS_PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const DBUS_TIMEOUT: Duration = Duration::from_millis(500);
const RESTORE_GRACE: Duration = Duration::from_millis(300);

/// One shared worker thread owns every held Linux audio/sleep effect so
/// overlapping sessions (dictation + Annotate capture) compose cleanly and
/// never double-duck or restore prematurely.
fn shared_worker() -> Option<Sender<SessionRequest>> {
    static WORKER: OnceLock<Option<Sender<SessionRequest>>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (requests, receiver) = mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("linux-audio-control".into())
                .spawn(move || serve_sessions(receiver, RESTORE_GRACE, hold_effect));
            if let Err(error) = &spawned {
                tracing::warn!(%error, "could not start Linux audio control");
            }
            spawned.ok().map(|_| requests)
        })
        .clone()
}

#[derive(Clone)]
pub(crate) struct AudioSuppressor {
    id: u64,
    hold: Hold,
    requests: Option<Sender<SessionRequest>>,
}

impl AudioSuppressor {
    /// "While dictating" for a capture, which does not prevent sleep.
    pub(crate) fn new(behavior: RecordingAudioBehavior) -> Self {
        Self::start(Hold::capture(behavior))
    }

    /// "While dictating" for a dictation, which also prevents idle sleep.
    pub(crate) fn dictation(behavior: RecordingAudioBehavior) -> Self {
        Self::start(Hold::dictation(behavior))
    }

    fn start(hold: Hold) -> Self {
        if hold.is_empty() {
            return Self {
                id: next_session_id(),
                hold,
                requests: None,
            };
        }
        Self {
            id: next_session_id(),
            hold,
            requests: shared_worker(),
        }
    }

    #[cfg(test)]
    fn with_requests_for_test(hold: Hold, requests: Sender<SessionRequest>) -> Self {
        Self {
            id: next_session_id(),
            hold,
            requests: (!hold.is_empty()).then_some(requests),
        }
    }

    pub(crate) fn suppress(&self) {
        if let Some(requests) = &self.requests {
            let _ = requests.send(SessionRequest::Suppress {
                id: self.id,
                hold: self.hold,
            });
        }
    }

    pub(crate) fn restore(&self) {
        if let Some(requests) = &self.requests {
            let _ = requests.send(SessionRequest::Restore { id: self.id });
        }
    }

    /// Restores what recording changed and runs `then` once a muted or
    /// lowered output is audible again (or at once if another session still
    /// holds it), so a tone it plays is heard. Anything else runs `then` at
    /// once, never behind a slow media player.
    pub(crate) fn restore_then(&self, then: impl FnOnce() + Send + 'static) {
        let Some(requests) = &self.requests else {
            return then();
        };
        if let Err(mpsc::SendError(SessionRequest::RestoreThen { then, .. })) =
            requests.send(SessionRequest::RestoreThen {
                id: self.id,
                then: Box::new(then),
            })
        {
            then();
        }
    }
}

impl Drop for AudioSuppressor {
    fn drop(&mut self) {
        if let Some(requests) = &self.requests {
            let _ = requests.send(SessionRequest::Drop {
                id: self.id,
                ack: None,
            });
        }
    }
}

/// One held environment effect; dropping it restores what it changed.
enum HeldEffect {
    Sleep(#[allow(dead_code)] Option<PreventSleep>),
    Audio(Suppressed),
}

impl Drop for HeldEffect {
    fn drop(&mut self) {
        if let Self::Audio(audio) = self {
            restore_audio(std::mem::replace(audio, Suppressed::Nothing));
        }
    }
}

fn hold_effect(effect: Effect) -> HeldEffect {
    match effect {
        Effect::Sleep => HeldEffect::Sleep(crate::audio::idle_sleep::prevent_sleep()),
        Effect::Mute => HeldEffect::Audio(suppress(RecordingAudioBehavior::Mute)),
        Effect::Duck => HeldEffect::Audio(suppress(RecordingAudioBehavior::Duck)),
        Effect::Pause => HeldEffect::Audio(suppress(RecordingAudioBehavior::PauseMedia)),
    }
}

enum Suppressed {
    Muted(Mixer),
    Ducked(output_ducking::Guard),
    Paused(PausedAudio),
    Nothing,
}

fn suppress(behavior: RecordingAudioBehavior) -> Suppressed {
    let started = std::time::Instant::now();
    let held = suppress_inner(behavior);
    crate::debug_log::dlog!(
        Info,
        "media.suppress",
        "other audio held back while dictating",
        behavior = format!("{behavior:?}"),
        outcome = match &held {
            Suppressed::Muted(_) => "muted".to_owned(),
            Suppressed::Ducked(_) => "ducked".to_owned(),
            Suppressed::Paused(held) => format!(
                "paused {} players, muted {} streams",
                held.players.len(),
                held.streams.len()
            ),
            Suppressed::Nothing => "nothing".to_owned(),
        },
        ms = started.elapsed().as_millis() as u64,
    );
    held
}

fn suppress_inner(behavior: RecordingAudioBehavior) -> Suppressed {
    if behavior == RecordingAudioBehavior::DoNothing {
        return Suppressed::Nothing;
    }
    // Read once per recording, here on the worker thread, so the dictation
    // loop never waits on the sound server. With Labs › Only on speakers
    // on, headphones leave other audio alone for this recording; idle sleep
    // is not part of this. With the lab off nothing runs pactl.
    if crate::labs::speakers_only() && !output_route::applies(output_route::default_output_route())
    {
        tracing::info!("left other audio alone while dictating on headphones");
        return Suppressed::Nothing;
    }
    match behavior {
        RecordingAudioBehavior::Mute => match Mixer::find() {
            Some(mixer) if mixer.mute(true) => Suppressed::Muted(mixer),
            Some(_) => Suppressed::Nothing,
            None => {
                tracing::warn!("cannot mute: neither wpctl nor pactl is installed");
                Suppressed::Nothing
            }
        },
        RecordingAudioBehavior::Duck => output_ducking::Guard::start(
            crate::app_settings::recording_duck_volume(),
            SinkVolume::find,
        )
        .map_or(Suppressed::Nothing, Suppressed::Ducked),
        RecordingAudioBehavior::PauseMedia => Suppressed::Paused(pause_players()),
        RecordingAudioBehavior::DoNothing => Suppressed::Nothing,
    }
}

fn restore_audio(audio: Suppressed) {
    match audio {
        Suppressed::Muted(mixer) => {
            mixer.mute(false);
        }
        Suppressed::Ducked(mut guard) => guard.restore(),
        Suppressed::Paused(held) => release_media(&held),
        Suppressed::Nothing => {}
    }
}

/// The default sink's volume for lowering: each channel through `pactl`,
/// which keeps the balance, else the one volume `wpctl` reports.
enum SinkVolume {
    Pactl,
    Wpctl,
}

impl SinkVolume {
    fn find() -> Option<Self> {
        [Self::Pactl, Self::Wpctl]
            .into_iter()
            .find(|volume| output_ducking::Volume::read(volume).is_some())
    }
}

/// pactl's raw volume for 100%.
const PA_VOLUME_NORM: f32 = 65536.0;

impl output_ducking::Volume for SinkVolume {
    fn read(&self) -> Option<Vec<f32>> {
        match self {
            Self::Pactl => {
                parse_pactl_volume(&run("pactl", &["get-sink-volume", "@DEFAULT_SINK@"])?)
            }
            Self::Wpctl => {
                parse_wpctl_volume(&run("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"])?)
                    .map(|volume| vec![volume])
            }
        }
    }

    fn write(&mut self, values: &[f32]) -> bool {
        match self {
            Self::Pactl => {
                let raw = values
                    .iter()
                    .map(|value| ((value * PA_VOLUME_NORM).round() as u32).to_string())
                    .collect::<Vec<_>>();
                let mut args = vec!["set-sink-volume", "@DEFAULT_SINK@"];
                args.extend(raw.iter().map(String::as_str));
                run("pactl", &args).is_some()
            }
            Self::Wpctl => values.first().is_some_and(|value| {
                run(
                    "wpctl",
                    &["set-volume", "@DEFAULT_AUDIO_SINK@", &format!("{value:.4}")],
                )
                .is_some()
            }),
        }
    }
}

/// Each channel's raw volume from `pactl get-sink-volume`, such as
/// `Volume: front-left: 32768 /  50% / -18.06 dB,   front-right: ...`.
fn parse_pactl_volume(output: &str) -> Option<Vec<f32>> {
    let line = output
        .lines()
        .find(|line| line.trim_start().starts_with("Volume:"))?;
    let values = line
        .trim_start()
        .trim_start_matches("Volume:")
        .split(',')
        .map(|channel| {
            let (_, rest) = channel.split_once(':')?;
            let raw: u32 = rest.split('/').next()?.trim().parse().ok()?;
            Some(raw as f32 / PA_VOLUME_NORM)
        })
        .collect::<Option<Vec<_>>>()?;
    (!values.is_empty()).then_some(values)
}

/// The volume from `wpctl get-volume`, such as `Volume: 0.47 [MUTED]`.
fn parse_wpctl_volume(output: &str) -> Option<f32> {
    output
        .trim()
        .strip_prefix("Volume:")?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
        .filter(|volume: &f32| volume.is_finite() && *volume >= 0.0)
}

/// The command-line mixer for the default output.
#[derive(Clone, Copy)]
enum Mixer {
    Wpctl,
    Pactl,
}

impl Mixer {
    fn find() -> Option<Self> {
        [Self::Wpctl, Self::Pactl]
            .into_iter()
            .find(|mixer| mixer.muted().is_some())
    }

    fn muted(self) -> Option<bool> {
        let output = match self {
            Self::Wpctl => run("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"])?,
            Self::Pactl => run("pactl", &["get-sink-mute", "@DEFAULT_SINK@"])?,
        };
        Some(match self {
            Self::Wpctl => output.contains("[MUTED]"),
            Self::Pactl => output.contains("yes"),
        })
    }

    /// Mutes or unmutes the default output. Muting reports whether this
    /// changed anything, so an already muted output is never unmuted later.
    fn mute(self, mute: bool) -> bool {
        if mute && self.muted() != Some(false) {
            return false;
        }
        let value = if mute { "1" } else { "0" };
        match self {
            Self::Wpctl => run("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", value]),
            Self::Pactl => run("pactl", &["set-sink-mute", "@DEFAULT_SINK@", value]),
        }
        .is_some()
    }
}

fn run(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Runs MPRIS calls on the worker thread, which blocks on them anyway.
fn with_session_bus<T: Default>(work: impl AsyncFnOnce(&Connection) -> T) -> T {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::warn!(%error, "cannot start the D-Bus runtime");
            return T::default();
        }
    };
    runtime.block_on(async {
        match tokio::time::timeout(DBUS_TIMEOUT, Connection::session()).await {
            Ok(Ok(bus)) => work(&bus).await,
            Ok(Err(error)) => {
                tracing::warn!(%error, "cannot reach the session D-Bus");
                T::default()
            }
            Err(_) => {
                tracing::warn!("the session D-Bus did not answer");
                T::default()
            }
        }
    })
}

async fn call<B, R>(
    bus: &Connection,
    destination: &str,
    path: &str,
    interface: &str,
    method: &str,
    body: &B,
) -> Option<R>
where
    B: serde::Serialize + zbus::Type,
    R: for<'d> serde::Deserialize<'d> + zbus::Type,
{
    let call = bus.call_method(Some(destination), path, Some(interface), method, body);
    let reply = tokio::time::timeout(DBUS_TIMEOUT, call).await.ok()?.ok()?;
    reply.body().deserialize().ok()
}

/// The MPRIS players on the bus, as far as pausing needs them. The real one
/// is the session D-Bus; tests fake it.
trait PlayerBus {
    /// Bus names of every MPRIS player.
    fn players(&mut self) -> Vec<String>;
    /// A player's identity (its display name), when it says.
    fn identity(&mut self, player: &str) -> Option<String>;
    fn status(&mut self, player: &str) -> Option<String>;
    /// The process that owns the player's bus name.
    fn pid(&mut self, player: &str) -> Option<u32>;
    fn pause(&mut self, player: &str) -> bool;
    fn wait(&mut self, how_long: Duration);
}

/// How long a player gets to act on Pause before its status is read again.
const PAUSE_VERIFY: Duration = Duration::from_millis(150);

/// What pausing did.
#[derive(Debug, Default, Eq, PartialEq)]
struct Paused {
    /// Players that were Playing and now are not: the ones to resume.
    paused: Vec<String>,
    /// Players that stayed Playing after Pause.
    stuck: Vec<String>,
}

/// Pauses every player whose PlaybackStatus is Playing (not just one),
/// checks each really stopped, and logs each one's before and after.
fn pause_playing(bus: &mut impl PlayerBus) -> Paused {
    let mut result = Paused::default();
    let mut asked = Vec::new();
    for player in bus.players() {
        let before = bus.status(&player);
        let identity = bus.identity(&player);
        crate::debug_log::dlog!(
            Debug,
            "media.suppress",
            "player found",
            player = player,
            identity = identity,
            status_before = before,
        );
        if before.as_deref() != Some("Playing") {
            continue;
        }
        let sent = bus.pause(&player);
        asked.push((player, identity, sent));
    }
    if asked.is_empty() {
        return result;
    }
    bus.wait(PAUSE_VERIFY);
    for (player, identity, sent) in asked {
        let after = bus.status(&player);
        if after.as_deref() == Some("Playing") {
            crate::debug_log::dlog!(
                Info,
                "media.suppress",
                "not_paused",
                player = player,
                identity = identity,
                pause_sent = sent,
                status_after = after,
            );
            result.stuck.push(player);
        } else {
            crate::debug_log::dlog!(
                Info,
                "media.suppress",
                "player paused",
                player = player,
                identity = identity,
                status_before = "Playing",
                status_after = after,
            );
            result.paused.push(player);
        }
    }
    result
}

struct SessionBus {
    runtime: tokio::runtime::Runtime,
    bus: Connection,
}

impl SessionBus {
    fn connect() -> Option<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .inspect_err(|error| tracing::warn!(%error, "cannot start the D-Bus runtime"))
            .ok()?;
        let bus = runtime
            .block_on(async { tokio::time::timeout(DBUS_TIMEOUT, Connection::session()).await })
            .ok()?
            .inspect_err(|error| tracing::warn!(%error, "cannot reach the session D-Bus"))
            .ok()?;
        Some(Self { runtime, bus })
    }
}

impl PlayerBus for SessionBus {
    fn players(&mut self) -> Vec<String> {
        let names: Vec<String> = self
            .runtime
            .block_on(call(
                &self.bus,
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "ListNames",
                &(),
            ))
            .unwrap_or_default();
        names
            .into_iter()
            .filter(|name| name.starts_with(MPRIS_PREFIX))
            .collect()
    }

    fn identity(&mut self, player: &str) -> Option<String> {
        let identity: OwnedVariant = self.runtime.block_on(call(
            &self.bus,
            player,
            MPRIS_PATH,
            "org.freedesktop.DBus.Properties",
            "Get",
            &("org.mpris.MediaPlayer2", "Identity"),
        ))?;
        <&str>::try_from(&identity).ok().map(str::to_owned)
    }

    fn status(&mut self, player: &str) -> Option<String> {
        self.runtime.block_on(playback_status(&self.bus, player))
    }

    fn pid(&mut self, player: &str) -> Option<u32> {
        self.runtime.block_on(call(
            &self.bus,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            &(player,),
        ))
    }

    fn pause(&mut self, player: &str) -> bool {
        self.runtime
            .block_on(call::<_, ()>(
                &self.bus,
                player,
                MPRIS_PATH,
                MPRIS_PLAYER,
                "Pause",
                &(),
            ))
            .is_some()
    }

    fn wait(&mut self, how_long: Duration) {
        std::thread::sleep(how_long);
    }
}

/// Pauses every playing MPRIS player; returns the bus names that stopped,
/// which are the only ones resumed later. A player that ignores Pause is
/// warned about, not resumed.
fn pause_players() -> PausedAudio {
    let Some(mut bus) = SessionBus::connect() else {
        return PausedAudio::default();
    };
    let result = pause_playing(&mut bus);
    let (streams, unhandled) = mute_stuck(&result.stuck, &mut bus, &mut PactlInputs);
    for player in &unhandled {
        let name = bus.identity(player).unwrap_or_else(|| player.clone());
        crate::linux::rune_hud::notify(&format!(
            "[W-MEDIA-NOTPAUSED] {name} kept playing when WordInk asked it to pause, and its audio could not be muted. Pause it yourself, or set \"While dictating\" to Mute."
        ));
    }
    PausedAudio {
        players: result.paused,
        streams,
    }
}

/// What a pause changed: the players WordInk paused, and the PipeWire
/// streams it muted for players that ignored Pause. Restore undoes exactly
/// these.
#[derive(Debug, Default, Eq, PartialEq)]
struct PausedAudio {
    players: Vec<String>,
    streams: Vec<u32>,
}

/// One playback stream, as the sound server lists it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct SinkInput {
    index: u32,
    muted: bool,
    pid: Option<u32>,
    binary: String,
    app_name: String,
}

/// The sound server's playback streams. `pactl` for real; faked in tests.
trait SinkInputs {
    fn list(&mut self) -> Vec<SinkInput>;
    fn set_mute(&mut self, index: u32, mute: bool) -> bool;
}

struct PactlInputs;

impl SinkInputs for PactlInputs {
    fn list(&mut self) -> Vec<SinkInput> {
        #[derive(serde::Deserialize)]
        struct Input {
            index: u32,
            #[serde(default)]
            mute: bool,
            #[serde(default)]
            properties: std::collections::HashMap<String, serde_json::Value>,
        }
        let Some(json) = run("pactl", &["-f", "json", "list", "sink-inputs"]) else {
            return Vec::new();
        };
        serde_json::from_str::<Vec<Input>>(&json)
            .unwrap_or_default()
            .into_iter()
            .map(|input| {
                let text = |key: &str| {
                    input
                        .properties
                        .get(key)
                        .and_then(|value| value.as_str())
                        .unwrap_or("")
                        .to_owned()
                };
                SinkInput {
                    index: input.index,
                    muted: input.mute,
                    pid: text("application.process.id").parse().ok(),
                    binary: text("application.process.binary"),
                    app_name: text("application.name"),
                }
            })
            .collect()
    }

    fn set_mute(&mut self, index: u32, mute: bool) -> bool {
        run(
            "pactl",
            &[
                "set-sink-input-mute",
                &index.to_string(),
                if mute { "1" } else { "0" },
            ],
        )
        .is_some()
    }
}

/// A player's name without the MPRIS prefix and any `.instanceN` suffix:
/// `org.mpris.MediaPlayer2.spotifast` is `spotifast`.
fn player_key(bus_name: &str) -> String {
    let name = bus_name.strip_prefix(MPRIS_PREFIX).unwrap_or(bus_name);
    let name = name.split(".instance").next().unwrap_or(name);
    name.to_lowercase()
}

/// Whether `input` is `player`'s stream: its process, or a binary or
/// application name that names the player or its identity.
fn belongs_to(input: &SinkInput, key: &str, pid: Option<u32>, identity: Option<&str>) -> bool {
    if pid.is_some() && input.pid == pid {
        return true;
    }
    let names = [input.binary.to_lowercase(), input.app_name.to_lowercase()];
    let identity = identity.map(str::to_lowercase);
    names.iter().any(|name| {
        !name.is_empty()
            && (name.contains(key)
                || identity
                    .as_deref()
                    .is_some_and(|identity| !identity.is_empty() && name.contains(identity)))
    })
}

/// For players that ignored Pause, mutes their playback streams. Returns the
/// streams muted (an already muted one is left alone and never unmuted) and
/// the players with no stream that could be muted.
fn mute_stuck(
    stuck: &[String],
    bus: &mut impl PlayerBus,
    inputs: &mut impl SinkInputs,
) -> (Vec<u32>, Vec<String>) {
    let mut muted = Vec::new();
    let mut unhandled = Vec::new();
    for player in stuck {
        let key = player_key(player);
        let pid = bus.pid(player);
        let identity = bus.identity(player);
        let mut handled = false;
        for input in inputs.list() {
            if !belongs_to(&input, &key, pid, identity.as_deref()) {
                continue;
            }
            if input.muted {
                // Already silent: nothing to do, and nothing to undo.
                handled = true;
                continue;
            }
            if inputs.set_mute(input.index, true)
                && inputs
                    .list()
                    .iter()
                    .any(|now| now.index == input.index && now.muted)
            {
                crate::debug_log::dlog!(
                    Info,
                    "media.suppress",
                    "muted_stream",
                    player = player,
                    stream = input.index,
                    application = input.app_name,
                    binary = input.binary,
                );
                muted.push(input.index);
                handled = true;
            }
        }
        if !handled {
            unhandled.push(player.clone());
        }
    }
    (muted, unhandled)
}

/// Puts back exactly what a pause changed: resumes the players WordInk
/// paused and unmutes the streams it muted.
fn release_media(held: &PausedAudio) {
    resume_players(&held.players);
    unmute_streams(&held.streams, &mut PactlInputs);
}

fn unmute_streams(streams: &[u32], inputs: &mut impl SinkInputs) {
    for stream in streams {
        let ok = inputs.set_mute(*stream, false);
        crate::debug_log::dlog!(
            Info,
            "media.restore",
            "unmuted_stream",
            stream = *stream,
            ok = ok,
        );
    }
}

async fn playback_status(bus: &Connection, name: &str) -> Option<String> {
    let status: OwnedVariant = call(
        bus,
        name,
        MPRIS_PATH,
        "org.freedesktop.DBus.Properties",
        "Get",
        &(MPRIS_PLAYER, "PlaybackStatus"),
    )
    .await?;
    <&str>::try_from(&status).ok().map(str::to_owned)
}

fn resume_players(players: &[String]) {
    if players.is_empty() {
        return;
    }
    with_session_bus(async |bus| {
        for name in players {
            let _ = call::<_, ()>(bus, name, MPRIS_PATH, MPRIS_PLAYER, "Play", &()).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeBus {
        /// (bus name, identity, status, ignores Pause)
        players: Vec<(&'static str, &'static str, &'static str, bool)>,
        pids: Vec<(&'static str, u32)>,
        pauses: Vec<String>,
        waited: Duration,
    }

    impl PlayerBus for FakeBus {
        fn players(&mut self) -> Vec<String> {
            self.players.iter().map(|p| p.0.to_owned()).collect()
        }
        fn identity(&mut self, player: &str) -> Option<String> {
            self.players
                .iter()
                .find(|p| p.0 == player)
                .map(|p| p.1.to_owned())
        }
        fn status(&mut self, player: &str) -> Option<String> {
            self.players
                .iter()
                .find(|p| p.0 == player)
                .map(|p| p.2.to_owned())
        }
        fn pid(&mut self, player: &str) -> Option<u32> {
            self.pids.iter().find(|p| p.0 == player).map(|p| p.1)
        }
        fn pause(&mut self, player: &str) -> bool {
            self.pauses.push(player.to_owned());
            if let Some(p) = self.players.iter_mut().find(|p| p.0 == player)
                && !p.3
            {
                p.2 = "Paused";
            }
            true
        }
        fn wait(&mut self, how_long: Duration) {
            self.waited += how_long;
        }
    }

    #[test]
    fn only_the_playing_player_is_paused_and_resumed() {
        let mut bus = FakeBus {
            players: vec![
                (
                    "org.mpris.MediaPlayer2.idle",
                    "Idle Player",
                    "Paused",
                    false,
                ),
                ("org.mpris.MediaPlayer2.music", "Music", "Playing", false),
            ],
            ..FakeBus::default()
        };
        let result = pause_playing(&mut bus);
        assert_eq!(bus.pauses, ["org.mpris.MediaPlayer2.music"]);
        assert_eq!(result.paused, ["org.mpris.MediaPlayer2.music"]);
        assert!(result.stuck.is_empty());
        assert_eq!(bus.waited, PAUSE_VERIFY, "status is re-read after a pause");
    }

    #[test]
    fn every_playing_player_is_paused_not_just_one() {
        let mut bus = FakeBus {
            players: vec![
                ("org.mpris.MediaPlayer2.a", "A", "Playing", false),
                ("org.mpris.MediaPlayer2.b", "B", "Playing", false),
                ("org.mpris.MediaPlayer2.c", "C", "Stopped", false),
            ],
            ..FakeBus::default()
        };
        let result = pause_playing(&mut bus);
        assert_eq!(result.paused.len(), 2);
        assert!(!bus.pauses.iter().any(|p| p.ends_with(".c")));
    }

    #[test]
    fn a_player_that_ignores_pause_is_reported_stuck_and_never_resumed() {
        let mut bus = FakeBus {
            players: vec![
                ("org.mpris.MediaPlayer2.browser", "Browser", "Playing", true),
                ("org.mpris.MediaPlayer2.music", "Music", "Playing", false),
            ],
            ..FakeBus::default()
        };
        let result = pause_playing(&mut bus);
        assert_eq!(result.stuck, ["org.mpris.MediaPlayer2.browser"]);
        assert_eq!(result.paused, ["org.mpris.MediaPlayer2.music"]);
    }

    #[test]
    fn nothing_playing_pauses_nothing_and_waits_for_nothing() {
        let mut bus = FakeBus {
            players: vec![("org.mpris.MediaPlayer2.a", "A", "Paused", false)],
            ..FakeBus::default()
        };
        assert_eq!(pause_playing(&mut bus), Paused::default());
        assert_eq!(bus.waited, Duration::ZERO);
    }

    #[test]
    fn sink_volumes_parse_per_channel() {
        assert_eq!(
            parse_pactl_volume(
                "Volume: front-left: 32768 /  50% / -18.06 dB,   front-right: 65536 / 100% / 0.00 dB\n        balance 0.00\n"
            ),
            Some(vec![0.5, 1.0])
        );
        assert_eq!(parse_pactl_volume("Connection failure"), None);
        assert_eq!(parse_wpctl_volume("Volume: 0.47\n"), Some(0.47));
        assert_eq!(parse_wpctl_volume("Volume: 0.25 [MUTED]\n"), Some(0.25));
    }

    #[test]
    fn doing_nothing_starts_no_worker() {
        let suppressor = AudioSuppressor::new(RecordingAudioBehavior::DoNothing);
        assert!(suppressor.requests.is_none());
        suppressor.suppress();
        suppressor.restore();
        let (ran, done) = mpsc::channel();
        suppressor.restore_then(move || ran.send(()).unwrap());
        assert!(done.try_recv().is_ok());
    }

    fn barrier(requests: &Sender<SessionRequest>) {
        let (ack, done) = mpsc::sync_channel(1);
        requests.send(SessionRequest::Barrier(ack)).unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn restoring_without_a_mute_runs_its_callback_first() {
        use std::sync::{Arc, Mutex};
        let events = Arc::new(Mutex::new(Vec::new()));
        let (requests, receiver) = mpsc::channel();
        let worker_events = events.clone();
        struct Logged(Effect, Arc<Mutex<Vec<&'static str>>>);
        impl Drop for Logged {
            fn drop(&mut self) {
                if self.0 == Effect::Pause {
                    self.1.lock().unwrap().push("resume");
                }
            }
        }
        let worker = std::thread::spawn(move || {
            serve_sessions(receiver, RESTORE_GRACE, move |effect| {
                Logged(effect, worker_events.clone())
            });
        });

        let suppressor = AudioSuppressor::with_requests_for_test(
            Hold::capture(RecordingAudioBehavior::PauseMedia),
            requests.clone(),
        );
        suppressor.suppress();
        let cb_events = events.clone();
        suppressor.restore_then(move || cb_events.lock().unwrap().push("then"));
        let idle_events = events.clone();
        suppressor.restore_then(move || idle_events.lock().unwrap().push("idle"));
        barrier(&requests);
        drop(suppressor);
        drop(requests);
        worker.join().unwrap();
        assert_eq!(*events.lock().unwrap(), ["then", "resume", "idle"]);
    }

    #[test]
    fn back_to_back_restore_and_suppress_stay_suppressed() {
        use std::sync::{Arc, Mutex};
        let log = Arc::new(Mutex::new(Vec::new()));
        let (requests, receiver) = mpsc::channel();
        let worker_log = log.clone();
        struct Logged(Arc<Mutex<Vec<&'static str>>>);
        impl Drop for Logged {
            fn drop(&mut self) {
                self.0.lock().unwrap().push("restore");
            }
        }
        let worker = std::thread::spawn(move || {
            serve_sessions(receiver, RESTORE_GRACE, move |_| {
                worker_log.lock().unwrap().push("suppress");
                Logged(worker_log.clone())
            });
        });
        let suppressor = AudioSuppressor::with_requests_for_test(
            Hold::capture(RecordingAudioBehavior::Mute),
            requests.clone(),
        );
        // Double-tap: the first tap's restore is followed at once by a start.
        suppressor.suppress();
        suppressor.restore();
        suppressor.suppress();
        std::thread::sleep(RESTORE_GRACE * 2);
        barrier(&requests);
        assert_eq!(*log.lock().unwrap(), ["suppress"]);
        // A lone restore applies once the grace period passes.
        suppressor.restore();
        std::thread::sleep(RESTORE_GRACE * 2);
        barrier(&requests);
        assert_eq!(*log.lock().unwrap(), ["suppress", "restore"]);
        // A later recording suppresses again.
        suppressor.suppress();
        drop(suppressor);
        drop(requests);
        worker.join().unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            ["suppress", "restore", "suppress", "restore"]
        );
    }

    #[test]
    fn overlapping_dictation_and_capture_restore_original_volume() {
        use std::sync::{Arc, Mutex};
        let values = Arc::new(Mutex::new(vec![1.0_f32, 0.75]));
        struct SharedVolume(Arc<Mutex<Vec<f32>>>);
        impl output_ducking::Volume for SharedVolume {
            fn read(&self) -> Option<Vec<f32>> {
                Some(self.0.lock().unwrap().clone())
            }
            fn write(&mut self, next: &[f32]) -> bool {
                *self.0.lock().unwrap() = next.to_vec();
                true
            }
        }
        let (requests, receiver) = mpsc::channel();
        let worker_values = values.clone();
        let worker = std::thread::spawn(move || {
            serve_sessions(receiver, Duration::ZERO, move |effect| {
                if effect == Effect::Duck {
                    let volume = SharedVolume(worker_values.clone());
                    output_ducking::Guard::start(0.2, move || Some(volume))
                } else {
                    None
                }
            });
        });

        let dictation = AudioSuppressor::with_requests_for_test(
            Hold::dictation(RecordingAudioBehavior::Duck),
            requests.clone(),
        );
        let capture = AudioSuppressor::with_requests_for_test(
            Hold::capture(RecordingAudioBehavior::Duck),
            requests.clone(),
        );

        dictation.suppress();
        barrier(&requests);
        std::thread::sleep(Duration::from_millis(200));
        assert!((values.lock().unwrap()[0] - 0.2).abs() < 0.02);

        capture.suppress();
        barrier(&requests);
        // Overlapping capture must not duck 20% down to 4%.
        assert!((values.lock().unwrap()[0] - 0.2).abs() < 0.02);

        // Dictation ends first; volume stays lowered for the capture.
        dictation.restore();
        barrier(&requests);
        assert!((values.lock().unwrap()[0] - 0.2).abs() < 0.02);

        // Capture drops; original volume (1.0, 0.75) is restored cleanly.
        drop(capture);
        barrier(&requests);
        let restored = values.lock().unwrap().clone();
        assert!((restored[0] - 1.0).abs() < 0.01, "got {restored:?}");
        assert!((restored[1] - 0.75).abs() < 0.01, "got {restored:?}");

        drop(dictation);
        drop(requests);
        worker.join().unwrap();
    }
}
