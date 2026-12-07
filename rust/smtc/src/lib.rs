// SMTC sync unit: owns a WinRT MediaPlayer on a dedicated COM thread and
// mirrors phone track state into the Windows media flyout, mirroring
// SmtcSyncService (C#) behavior including disconnect clearing.

use std::path::PathBuf;
use std::sync::{mpsc, Mutex};
use std::time::Duration;
use windows::core::HSTRING;
use windows::Foundation::{TimeSpan, TypedEventHandler, Uri};
use windows::Media::Core::MediaSource;
use windows::Media::Playback::MediaPlayer;
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
    SystemMediaTransportControls, SystemMediaTransportControlsButtonPressedEventArgs,
    SystemMediaTransportControlsTimelineProperties,
};
use windows::Storage::StorageFile;
use windows::Storage::Streams::RandomAccessStreamReference;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

#[derive(Debug, Clone, Default)]
pub struct SmtcTrack {
    pub connected: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub thumbnail_path: Option<PathBuf>,
    pub is_playing: bool,
    pub duration_ms: i64,
    pub position_ms: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SmtcEvent {
    /// SystemMediaTransportControlsButton raw code (Play=0, Pause=1, Next=3, Previous=4).
    Button(i32),
    /// Requested absolute playback position, ms.
    Seek(i64),
}

enum Cmd {
    Update(SmtcTrack),
    Shutdown,
}

pub struct SmtcHandle {
    tx: Mutex<mpsc::Sender<Cmd>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    event_rx: Mutex<Option<mpsc::Receiver<SmtcEvent>>>,
}

impl SmtcHandle {
    /// Spawns the COM thread. `silence_path` is the looping silent wav.
    /// Events are drained via `take_event_receiver` (single consumer).
    pub fn start(silence_path: PathBuf) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
        let (event_tx, event_rx) = mpsc::channel::<SmtcEvent>();
        let thread = std::thread::Builder::new()
            .name("scrcpybar-smtc".into())
            .spawn(move || thread_main(cmd_rx, event_tx, silence_path))
            .expect("spawn smtc thread");
        SmtcHandle {
            tx: Mutex::new(cmd_tx),
            thread: Mutex::new(Some(thread)),
            event_rx: Mutex::new(Some(event_rx)),
        }
    }

    pub fn take_event_receiver(&self) -> Option<mpsc::Receiver<SmtcEvent>> {
        self.event_rx.lock().unwrap().take()
    }

    pub fn update(&self, track: SmtcTrack) {
        let _ = self.tx.lock().unwrap().send(Cmd::Update(track));
    }
}

impl Drop for SmtcHandle {
    fn drop(&mut self) {
        let _ = self.tx.lock().unwrap().send(Cmd::Shutdown);
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

struct LastState {
    title: String,
    artist: String,
    playing: Option<bool>,
    art_path: String,
}

fn art_str(track: &SmtcTrack) -> String {
    track
        .thumbnail_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

fn needs_metadata_update(last: &LastState, track: &SmtcTrack) -> bool {
    track.title != last.title
        || track.artist != last.artist
        || track.is_playing != last.playing.unwrap_or(!track.is_playing)
        || art_str(track) != last.art_path
}

struct ComState {
    player: MediaPlayer,
    smtc: SystemMediaTransportControls,
    last: LastState,
    was_connected: bool,
}

fn absolute_string(p: &std::path::Path) -> String {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).display().to_string()
}

fn thread_main(cmd_rx: mpsc::Receiver<Cmd>, event_tx: mpsc::Sender<SmtcEvent>, silence_path: PathBuf) {
    let mut state = match setup(&event_tx, &silence_path) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("SMTC setup failed: {e:?}");
            return;
        }
    };
    tracing::info!("Windows Media Controls (SMTC) bridge initialized");
    loop {
        match cmd_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Cmd::Update(track)) => {
                if let Err(e) = apply_update(&mut state, &track) {
                    tracing::warn!("SMTC sync iteration failed: {e:?}");
                }
            }
            Ok(Cmd::Shutdown) => {
                let _ = state.player.Close();
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn setup(event_tx: &mpsc::Sender<SmtcEvent>, silence_path: &std::path::Path) -> windows::core::Result<ComState> {
    unsafe {
        RoInitialize(RO_INIT_MULTITHREADED)?;
    }
    let player = MediaPlayer::new()?;
    player.CommandManager()?.SetIsEnabled(false)?;

    let abs_silence = std::path::absolute(silence_path).unwrap_or_else(|_| silence_path.to_path_buf());
    let silence_uri = format!("file:///{}", abs_silence.display().to_string().replace('\\', "/"));
    let uri = Uri::CreateUri(&HSTRING::from(silence_uri))?;
    let source = MediaSource::CreateFromUri(&uri)?;
    player.SetSource(&source)?;
    player.SetIsLoopingEnabled(true)?;
    player.SetVolume(0.0)?;

    let smtc = player.SystemMediaTransportControls()?;
    smtc.SetIsEnabled(true)?;
    smtc.SetIsPlayEnabled(true)?;
    smtc.SetIsPauseEnabled(true)?;
    smtc.SetIsNextEnabled(true)?;
    smtc.SetIsPreviousEnabled(true)?;

    let ev = event_tx.clone();
    let _ = smtc.ButtonPressed(&TypedEventHandler::new(
        move |_sender: windows::core::Ref<SystemMediaTransportControls>,
              args: windows::core::Ref<SystemMediaTransportControlsButtonPressedEventArgs>| {
            if let Ok(a) = args.ok() {
                if let Ok(button) = a.Button() {
                    let _ = ev.send(SmtcEvent::Button(button.0));
                }
            }
            Ok(())
        },
    ));
    let ev2 = event_tx.clone();
    let _ = smtc.PlaybackPositionChangeRequested(&TypedEventHandler::new(
        move |_sender: windows::core::Ref<SystemMediaTransportControls>,
              args: windows::core::Ref<PlaybackPositionChangeRequestedEventArgs>| {
            if let Ok(a) = args.ok() {
                if let Ok(pos) = a.RequestedPlaybackPosition() {
                    let _ = ev2.send(SmtcEvent::Seek(pos.Duration / 10_000));
                }
            }
            Ok(())
        },
    ));

    Ok(ComState {
        player,
        smtc,
        last: LastState {
            title: String::new(),
            artist: String::new(),
            playing: None,
            art_path: String::new(),
        },
        was_connected: false,
    })
}

fn apply_update(state: &mut ComState, track: &SmtcTrack) -> windows::core::Result<()> {
    if track.connected {
        state.was_connected = true;
        if needs_metadata_update(&state.last, track) {
            state.last.title = track.title.clone();
            state.last.artist = track.artist.clone();
            state.last.playing = Some(track.is_playing);

            let updater = state.smtc.DisplayUpdater()?;
            updater.SetType(MediaPlaybackType::Music)?;
            let music = updater.MusicProperties()?;
            music.SetTitle(&HSTRING::from(if track.title.trim().is_empty() {
                "Scrcpy".to_string()
            } else {
                track.title.clone()
            }))?;
            music.SetArtist(&HSTRING::from(if track.artist.trim().is_empty() {
                track.album_artist.clone()
            } else {
                track.artist.clone()
            }))?;
            music.SetAlbumArtist(&HSTRING::from(track.album_artist.clone()))?;
            music.SetAlbumTitle(&HSTRING::from(track.album.clone()))?;

            let art = art_str(track);
            let thumb_path = track.thumbnail_path.clone().filter(|p| p.exists());
            match thumb_path {
                Some(p) => {
                    let abs = absolute_string(&p);
                    match load_thumbnail(&abs) {
                        Ok(reference) => {
                            match updater.SetThumbnail(&reference) {
                                Ok(()) => state.last.art_path = art,
                                Err(e) => tracing::warn!("SMTC thumbnail set failed: {e:?}"),
                            }
                        }
                        Err(e) => tracing::warn!("SMTC thumbnail load failed: {e:?}"),
                    }
                }
                None => {
                    let _ = updater.SetThumbnail(None::<&RandomAccessStreamReference>);
                    state.last.art_path = String::new();
                }
            }
            updater.Update()?;
        }

        state.smtc.SetPlaybackStatus(if track.is_playing {
            MediaPlaybackStatus::Playing
        } else {
            MediaPlaybackStatus::Paused
        })?;
        if track.is_playing {
            state.player.Play()?;
        } else {
            state.player.Pause()?;
        }

        if track.duration_ms > 0 {
            let timeline = SystemMediaTransportControlsTimelineProperties::new()?;
            timeline.SetStartTime(ts_ms(0))?;
            timeline.SetEndTime(ts_ms(track.duration_ms))?;
            timeline.SetMinSeekTime(ts_ms(0))?;
            timeline.SetMaxSeekTime(ts_ms(track.duration_ms))?;
            timeline.SetPosition(ts_ms(track.position_ms.clamp(0, track.duration_ms)))?;
            state.smtc.UpdateTimelineProperties(&timeline)?;
        }
        return Ok(());
    }

    if state.was_connected {
        // Phone disconnected: clear the session instead of a phantom track.
        state.was_connected = false;
        state.last.title.clear();
        state.last.artist.clear();
        state.last.playing = None;
        state.last.art_path.clear();

        let updater = state.smtc.DisplayUpdater()?;
        let music = updater.MusicProperties()?;
        music.SetTitle(&HSTRING::from(""))?;
        music.SetArtist(&HSTRING::from(""))?;
        music.SetAlbumArtist(&HSTRING::from(""))?;
        music.SetAlbumTitle(&HSTRING::from(""))?;
        let _ = updater.SetThumbnail(None::<&RandomAccessStreamReference>);
        updater.Update()?;
        state.smtc.SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
        state.player.Pause()?;
    }
    Ok(())
}

fn load_thumbnail(abs_path: &str) -> windows::core::Result<RandomAccessStreamReference> {
    let op = StorageFile::GetFileFromPathAsync(&HSTRING::from(abs_path))?;
    let file = futures::executor::block_on(async move { op.await })?;
    RandomAccessStreamReference::CreateFromFile(&file)
}

fn ts_ms(ms: i64) -> TimeSpan {
    TimeSpan { Duration: ms * 10_000 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SmtcTrack {
        SmtcTrack {
            connected: true,
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            album_artist: "App".into(),
            thumbnail_path: Some(PathBuf::from("/tmp/cover.jpg")),
            is_playing: true,
            duration_ms: 200_000,
            position_ms: 61_000,
        }
    }

    #[test]
    fn needs_update_on_changes() {
        let last = LastState { title: "Song".into(), artist: "Artist".into(), playing: Some(true), art_path: "/tmp/cover.jpg".into() };
        assert!(!needs_metadata_update(&last, &sample()));
        let mut t = sample();
        t.title = "Other".into();
        assert!(needs_metadata_update(&last, &t));
        let mut t = sample();
        t.is_playing = false;
        assert!(needs_metadata_update(&last, &t));
        let mut t = sample();
        t.thumbnail_path = None;
        assert!(needs_metadata_update(&last, &t));
    }

    #[test]
    fn absolute_string_has_no_dotdot() {
        let s = absolute_string(std::path::Path::new("a/../b/cover.jpg"));
        assert!(!s.contains(".."), "normalized path expected, got {s}");
        assert!(std::path::Path::new(&s).is_absolute());
    }
}