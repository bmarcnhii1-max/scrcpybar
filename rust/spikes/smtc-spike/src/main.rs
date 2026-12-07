use std::sync::mpsc;
use std::time::Duration;
use windows::core::{HSTRING, Result};
use windows::Foundation::{TimeSpan, Uri};
use windows::Media::Core::MediaSource;
use windows::Media::Playback::MediaPlayer;
use windows::Media::{
    MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
    SystemMediaTransportControlsButtonPressedEventArgs, SystemMediaTransportControlsTimelineProperties,
};
use windows::Storage::StorageFile;
use windows::Storage::Streams::RandomAccessStreamReference;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

fn ts(secs: i64) -> TimeSpan {
    TimeSpan { Duration: secs * 10_000_000 }
}

fn thread_main(ready: mpsc::Sender<String>) {
    if let Err(e) = futures::executor::block_on(run(ready)) {
        eprintln!("SMTC-SPIKE ERROR: {e:?}");
    }
}

async fn run(ready: mpsc::Sender<String>) -> Result<()> {
    unsafe {
        RoInitialize(RO_INIT_MULTITHREADED)?;
    }

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let silence = root.join("ScrcpyBar.Bridge/silence.wav");
    let thumb = root.join("docs/discord-assets/logo.png");

    eprintln!("STEP player-new");
    let player = MediaPlayer::new()?;
    player.CommandManager()?.SetIsEnabled(false)?;

    // WinRT path APIs reject "." / ".." segments (and "\?" prefixes from
    // fs::canonicalize): normalize lexically with path::absolute instead.
    let silence = std::path::absolute(&silence).unwrap_or(silence);
    let thumb = std::path::absolute(&thumb).unwrap_or(thumb);
    let silence_uri = format!("file:///{}", silence.display().to_string().replace('\\', "/"));
    eprintln!("STEP create-uri {silence_uri}");
    let uri = Uri::CreateUri(&HSTRING::from(silence_uri))?;
    eprintln!("STEP create-source");
    let source = MediaSource::CreateFromUri(&uri)?;
    player.SetSource(&source)?;
    player.SetIsLoopingEnabled(true)?;
    player.SetVolume(0.0)?;

    eprintln!("STEP smtc-getter");
    let smtc = player.SystemMediaTransportControls()?;
    smtc.SetIsEnabled(true)?;
    smtc.SetIsPlayEnabled(true)?;
    smtc.SetIsPauseEnabled(true)?;
    smtc.SetIsNextEnabled(true)?;
    smtc.SetIsPreviousEnabled(true)?;

    let updater = smtc.DisplayUpdater()?;
    updater.SetType(MediaPlaybackType::Music)?;
    let music = updater.MusicProperties()?;
    music.SetTitle(&HSTRING::from("Spike Title"))?;
    music.SetArtist(&HSTRING::from("Spike Artist"))?;
    music.SetAlbumArtist(&HSTRING::from("Spike Album"))?;
    music.SetAlbumTitle(&HSTRING::from("Spike Album"))?;

    eprintln!("STEP getfile {}", thumb.display());
    let op = StorageFile::GetFileFromPathAsync(&HSTRING::from(thumb.display().to_string()))?;
    let file = op.await?;
    let reference = RandomAccessStreamReference::CreateFromFile(&file)?;
    updater.SetThumbnail(&reference)?;
    updater.Update()?;

    eprintln!("STEP timeline");
    let timeline = SystemMediaTransportControlsTimelineProperties::new()?;
    timeline.SetStartTime(ts(0))?;
    timeline.SetEndTime(ts(180))?;
    timeline.SetMinSeekTime(ts(0))?;
    timeline.SetMaxSeekTime(ts(180))?;
    timeline.SetPosition(ts(30))?;
    smtc.UpdateTimelineProperties(&timeline)?;

    let _tok1 = smtc.ButtonPressed(&windows::Foundation::TypedEventHandler::new(
        |_sender: windows::core::Ref<windows::Media::SystemMediaTransportControls>,
         args: windows::core::Ref<SystemMediaTransportControlsButtonPressedEventArgs>| {
            match args.ok().and_then(|a| a.Button()) {
                Ok(button) => println!("SMTC-SPIKE EVENT button={}", button.0),
                Err(e) => println!("SMTC-SPIKE EVENTERR {e:?}"),
            }
            Ok(())
        },
    ))?;
    let _tok2 = smtc.PlaybackPositionChangeRequested(&windows::Foundation::TypedEventHandler::new(
        |_sender: windows::core::Ref<windows::Media::SystemMediaTransportControls>,
         args: windows::core::Ref<PlaybackPositionChangeRequestedEventArgs>| {
            match args.ok().and_then(|a| a.RequestedPlaybackPosition()) {
                Ok(pos) => println!("SMTC-SPIKE SEEK positionMs={}", pos.Duration / 10_000),
                Err(e) => println!("SMTC-SPIKE SEEKERR {e:?}"),
            }
            Ok(())
        },
    ))?;

    eprintln!("STEP play");
    player.Play()?;
    let _ = ready.send("ready".to_string());
    println!("SMTC-SPIKE READY (session should be visible in the media flyout)");
    std::future::pending::<()>().await;
    Ok(())
}

fn main() {
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::Builder::new()
        .name("smtc-spike".into())
        .spawn(move || thread_main(tx))
        .expect("spawn spike thread");
    match rx.recv_timeout(Duration::from_secs(15)) {
        Ok(_) => {
            println!("SMTC-SPIKE MAIN: ready received, idling 120s (run check_smtc_sessions.ps1 now)");
            std::thread::sleep(Duration::from_secs(120));
        }
        Err(e) => {
            eprintln!("SMTC-SPIKE MAIN: no ready signal: {e}");
            std::process::exit(1);
        }
    }
}