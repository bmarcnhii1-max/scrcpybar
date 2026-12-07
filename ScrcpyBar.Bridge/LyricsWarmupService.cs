using System;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace ScrcpyBar.Bridge;

/// <summary>
/// Warms the lyrics cache in the background.
///
/// The widget asks for lyrics on demand, but a cold lookup means a round trip to lrclib.net
/// which can take several seconds. Prefetching as soon as the track changes keeps the request
/// from the widget fast and keeps the widget's own short timeout from killing the lookup.
/// </summary>
public class LyricsWarmupService : BackgroundService
{
    private static readonly TimeSpan PollInterval = TimeSpan.FromSeconds(10);
    private static readonly TimeSpan RetryInterval = TimeSpan.FromMinutes(2);

    private readonly AdbService _adb;
    private readonly LyricsService _lyrics;
    private readonly ILogger<LyricsWarmupService> _logger;
    private string _lastKey = "";
    private DateTime _lastRetryAt = DateTime.MinValue;

    public LyricsWarmupService(AdbService adb, LyricsService lyrics, ILogger<LyricsWarmupService> logger)
    {
        _adb = adb;
        _lyrics = lyrics;
        _logger = logger;
    }

    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        while (!stoppingToken.IsCancellationRequested)
        {
            try
            {
                await WarmAsync(stoppingToken);
            }
            catch (OperationCanceledException)
            {
                return;
            }
            catch (Exception ex)
            {
                _logger.LogWarning("Lyrics warmup failed: {Message}", ex.Message);
            }

            try
            {
                await Task.Delay(PollInterval, stoppingToken);
            }
            catch (OperationCanceledException)
            {
                return;
            }
        }
    }

    private async Task WarmAsync(CancellationToken ct)
    {
        var track = await _adb.GetNowPlayingAsync();
        if (!track.HasTrack || string.IsNullOrWhiteSpace(track.Title))
        {
            _lastKey = "";
            return;
        }

        string key = $"{track.PackageName}|{track.Title}|{track.Artist}";
        if (key == _lastKey)
        {
            return;
        }

        _lastKey = key;
        var result = await _lyrics.GetAsync(track.Title, track.Artist, track.DurationMs, ct: ct);

        if (!result.Found && result.Source == "unavailable")
        {
            await RetryUntilFoundAsync(key, ct);
        }
    }

    private async Task RetryUntilFoundAsync(string key, CancellationToken ct)
    {
        // Bounded: a track without lyrics used to force-refresh every provider
        // every two minutes for as long as it played, because _lastKey is only
        // updated by WarmAsync, which this loop blocks.
        const int maxAttempts = 3;
        for (int attempt = 0; attempt < maxAttempts && key == _lastKey && !ct.IsCancellationRequested; attempt++)
        {
            try
            {
                await Task.Delay(RetryInterval, ct);
            }
            catch (OperationCanceledException)
            {
                return;
            }

            if (key != _lastKey || ct.IsCancellationRequested)
            {
                return;
            }

            try
            {
                var fresh = await _adb.GetNowPlayingAsync();
                if (!fresh.HasTrack)
                {
                    return;
                }

                // The track changed while waiting: stop. The outer poll loop
                // picks the new track up instead of warming it from this stale key.
                string freshKey = $"{fresh.PackageName}|{fresh.Title}|{fresh.Artist}";
                if (freshKey != key)
                {
                    return;
                }

                var result = await _lyrics.GetAsync(fresh.Title, fresh.Artist, fresh.DurationMs, forceRefresh: true, ct: ct);
                if (result.Found || result.Source != "unavailable")
                {
                    // Found, or a definitive answer (e.g. not on any provider):
                    // retrying only re-hits throttled providers for nothing.
                    return;
                }
            }
            catch (OperationCanceledException)
            {
                return;
            }
            catch (Exception ex)
            {
                _logger.LogWarning("Lyrics warmup retry failed: {Message}", ex.Message);
            }
        }
    }
}
