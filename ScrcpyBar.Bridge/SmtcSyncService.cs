using System;
using System.IO;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;
using Windows.Media;
using Windows.Media.Core;
using Windows.Media.Playback;
using Windows.Storage;
using Windows.Storage.Streams;

namespace ScrcpyBar.Bridge;

public class SmtcSyncService : IHostedService
{
    private readonly AdbService _adb;
    private readonly ILogger<SmtcSyncService> _logger;
    private readonly object _stateGate = new();
    private MediaPlayer? _player;
    private SystemMediaTransportControls? _smtc;
    private CancellationTokenSource? _cts;
    private Task? _pollingTask;
    private string _lastArtPath = "";
    private DateTime _lastLoopErrorLog = DateTime.MinValue;

    public SmtcSyncService(AdbService adb, ILogger<SmtcSyncService> logger)
    {
        _adb = adb;
        _logger = logger;
    }

    public Task StartAsync(CancellationToken cancellationToken)
    {
        try
        {
            _player = new MediaPlayer();
            _player.CommandManager.IsEnabled = false;

            var silencePath = ResolveSilencePath();
            if (silencePath.Length > 0)
            {
                _player.Source = MediaSource.CreateFromUri(new Uri(silencePath));
                _player.IsLoopingEnabled = true;
                _player.Volume = 0.0; // 100% silent
            }

            _smtc = _player.SystemMediaTransportControls;
            _smtc.IsEnabled = true;
            _smtc.IsPlayEnabled = true;
            _smtc.IsPauseEnabled = true;
            _smtc.IsNextEnabled = true;
            _smtc.IsPreviousEnabled = true;

            _smtc.ButtonPressed += (sender, args) => _ = HandleButtonPressedAsync(args);
            _smtc.PlaybackPositionChangeRequested += (sender, args) => _ = HandleSeekAsync(args);

            _cts = new CancellationTokenSource();
            _pollingTask = PollingLoopAsync(_cts.Token);
            _logger.LogInformation("Windows Media Controls (SMTC) bridge initialized successfully!");
        }
        catch (Exception ex)
        {
            _logger.LogError(ex, "Failed to initialize SMTC bridge");
        }

        return Task.CompletedTask;
    }

    private async Task HandleButtonPressedAsync(SystemMediaTransportControlsButtonPressedEventArgs args)
    {
        try
        {
            _logger.LogInformation("SMTC Button pressed: {Button}", args.Button);
            switch (args.Button)
            {
                case SystemMediaTransportControlsButton.Play:
                case SystemMediaTransportControlsButton.Pause:
                    await _adb.PlayPauseAsync();
                    break;
                case SystemMediaTransportControlsButton.Next:
                    await _adb.NextTrackAsync();
                    break;
                case SystemMediaTransportControlsButton.Previous:
                    await _adb.PreviousTrackAsync();
                    break;
            }
        }
        catch (Exception ex)
        {
            _logger.LogWarning("Error handling SMTC button: {Msg}", ex.Message);
        }
    }

    private async Task HandleSeekAsync(PlaybackPositionChangeRequestedEventArgs args)
    {
        try
        {
            var track = await _adb.GetNowPlayingAsync(forceRefresh: true);
            long positionMs = (long)Math.Max(0, args.RequestedPlaybackPosition.TotalMilliseconds);
            long durationMs = track.DurationMs;
            bool applied = false;

            if (durationMs > 0)
            {
                applied = await _adb.SeekToPositionAsync(positionMs, durationMs);
                if (!applied)
                {
                    await Task.Delay(250);
                    applied = await _adb.SeekToPositionAsync(positionMs, durationMs);
                }
            }

            AppendSeekLog(positionMs, track.PositionMs, durationMs, applied);
        }
        catch (Exception ex)
        {
            _logger.LogWarning("Error handling SMTC seek: {Msg}", ex.Message);
        }
    }

    private static readonly object SeekLogGate = new();

    // Serialize the size check + append so concurrent seeks cannot both pass
    // the rotate check and grow the log past its cap.
    private void AppendSeekLog(long positionMs, long currentMs, long durationMs, bool applied)
    {
        try
        {
            var seekLogPath = Path.Combine(AppPaths.EnsureDataDir(), "smtc_seek.log");
            lock (SeekLogGate)
            {
                var seekLog = new FileInfo(seekLogPath);
                if (seekLog.Exists && seekLog.Length > 1_000_000)
                {
                    seekLog.Delete();
                }
                File.AppendAllText(
                    seekLogPath,
                    $"{DateTime.Now:O} requested={positionMs} current={currentMs} duration={durationMs} applied={applied}{Environment.NewLine}");
            }
        }
        catch
        {
        }
    }

    private async Task PollingLoopAsync(CancellationToken ct)
    {
        string lastTitle = "";
        string lastArtist = "";
        bool? lastPlaying = null;
        bool wasConnected = false;

        while (!ct.IsCancellationRequested)
        {
            try
            {
                var track = await _adb.GetNowPlayingAsync();
                SystemMediaTransportControls? smtc;
                MediaPlayer? player;
                lock (_stateGate)
                {
                    smtc = _smtc;
                    player = _player;
                }

                if (smtc != null && player != null && track.Connected)
                {
                    wasConnected = true;
                    if (track.Title != lastTitle || track.Artist != lastArtist || track.IsPlaying != lastPlaying || track.AlbumArtPath != _lastArtPath)
                    {
                        lastTitle = track.Title;
                        lastArtist = track.Artist;
                        lastPlaying = track.IsPlaying;

                        var updater = smtc.DisplayUpdater;
                        updater.Type = MediaPlaybackType.Music;
                        updater.MusicProperties.Title = string.IsNullOrWhiteSpace(track.Title) ? "Scrcpy" : track.Title;
                        updater.MusicProperties.Artist = string.IsNullOrWhiteSpace(track.Artist) ? track.AppName : track.Artist;
                        updater.MusicProperties.AlbumArtist = track.AppName;
                        updater.MusicProperties.AlbumTitle = track.Album;
                        if (!string.IsNullOrWhiteSpace(track.AlbumArtPath) && File.Exists(track.AlbumArtPath))
                        {
                            try
                            {
                                var artFile = await StorageFile.GetFileFromPathAsync(track.AlbumArtPath);
                                updater.Thumbnail = RandomAccessStreamReference.CreateFromFile(artFile);
                                // Only remember the art path once the thumbnail is actually set:
                                // recording it upfront meant a late-appearing file was never retried.
                                _lastArtPath = track.AlbumArtPath;
                            }
                            catch (Exception ex)
                            {
                                _logger.LogWarning("SMTC thumbnail failed: {Msg}", ex.Message);
                            }
                        }
                        else
                        {
                            // No artwork for this track: clear the previous track's cover.
                            updater.Thumbnail = null;
                            _lastArtPath = "";
                        }
                        updater.Update();
                    }

                    smtc.PlaybackStatus = track.IsPlaying ? MediaPlaybackStatus.Playing : MediaPlaybackStatus.Paused;
                    if (track.IsPlaying)
                    {
                        player.Play();
                    }
                    else
                    {
                        player.Pause();
                    }

                    if (track.DurationMs > 0)
                    {
                        var timeline = new SystemMediaTransportControlsTimelineProperties
                        {
                            StartTime = TimeSpan.Zero,
                            EndTime = TimeSpan.FromMilliseconds(track.DurationMs),
                            MinSeekTime = TimeSpan.Zero,
                            MaxSeekTime = TimeSpan.FromMilliseconds(track.DurationMs),
                            Position = TimeSpan.FromMilliseconds(Math.Clamp(track.PositionMs, 0, track.DurationMs))
                        };
                        smtc.UpdateTimelineProperties(timeline);
                    }
                }
                else if (smtc != null && player != null && wasConnected)
                {
                    // Phone disconnected: clear the session instead of leaving a phantom
                    // track in the Windows media flyout indefinitely.
                    wasConnected = false;
                    lastTitle = "";
                    lastArtist = "";
                    lastPlaying = null;
                    _lastArtPath = "";

                    var updater = smtc.DisplayUpdater;
                    updater.MusicProperties.Title = "";
                    updater.MusicProperties.Artist = "";
                    updater.MusicProperties.AlbumArtist = "";
                    updater.MusicProperties.AlbumTitle = "";
                    updater.Thumbnail = null;
                    updater.Update();
                    smtc.PlaybackStatus = MediaPlaybackStatus.Closed;
                    player.Pause();
                }
            }
            catch (OperationCanceledException)
            {
                return;
            }
            catch (Exception ex)
            {
                // Rate-limited (poll runs every second): a broken SMTC must be visible
                // in the log instead of vanishing into an empty catch.
                if (DateTime.UtcNow - _lastLoopErrorLog > TimeSpan.FromMinutes(1))
                {
                    _lastLoopErrorLog = DateTime.UtcNow;
                    _logger.LogWarning("SMTC sync iteration failed: {Message}", ex.Message);
                }
            }

            try
            {
                await Task.Delay(1000, ct);
            }
            catch (OperationCanceledException)
            {
                return;
            }
        }
    }

    public async Task StopAsync(CancellationToken cancellationToken)
    {
        _cts?.Cancel();

        // Let the polling loop finish before disposing the objects it snapshots:
        // disposing first raced player.Play()/Pause() into ObjectDisposedException.
        if (_pollingTask != null)
        {
            try
            {
                await _pollingTask.WaitAsync(TimeSpan.FromSeconds(3), cancellationToken);
            }
            catch
            {
            }
        }

        MediaPlayer? player;
        lock (_stateGate)
        {
            _smtc = null;
            player = _player;
            _player = null;
        }

        try { player?.Pause(); } catch { }
        try { player?.Dispose(); } catch { }
    }

    /// <summary>
    /// Extracts the embedded silence.wav into the data dir (once) and returns its path,
    /// falling back to the legacy "next to the exe" locations.
    /// </summary>
    private static string ResolveSilencePath()
    {
        var dataDir = AppPaths.EnsureDataDir();
        var candidate = Path.Combine(dataDir, "silence.wav");
        if (!File.Exists(candidate))
        {
            try
            {
                using var stream = typeof(SmtcSyncService).Assembly.GetManifestResourceStream("silence.wav");
                if (stream != null)
                {
                    using var output = File.Create(candidate);
                    stream.CopyTo(output);
                }
            }
            catch
            {
            }
        }

        if (File.Exists(candidate))
        {
            return candidate;
        }

        string? legacy = new[]
        {
            Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "silence.wav"),
            Path.Combine(AppContext.BaseDirectory, "silence.wav")
        }.FirstOrDefault(File.Exists);
        return legacy ?? "";
    }
}
