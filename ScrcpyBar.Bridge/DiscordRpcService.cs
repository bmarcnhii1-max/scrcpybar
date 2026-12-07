using System;
using System.IO;
using System.IO.Pipes;
using System.Text;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace ScrcpyBar.Bridge;

/// <summary>
/// Discord Rich Presence for the current phone track, via the local Discord IPC
/// socket (no external NuGet needed). Disabled until a Discord application
/// client ID is configured — see appsettings.json ("Discord:ClientId") or the
/// SCRCPYBAR_DISCORD_CLIENT_ID environment variable.
/// </summary>
public sealed class DiscordRpcService : IHostedService, IDisposable
{
    private const int ProtocolVersion = 1;

    /// <summary>Built-in fallback so the single-file exe works with zero setup.</summary>
    private const string DefaultClientId = "1578780835404841000";

    // Discord shows presence images only by pre-uploaded asset key
    // (Developer Portal → Rich Presence → Art Assets). Arbitrary per-track
    // covers are impossible: IPC accepts no external URLs.
    private const string LargeImageKey = "logo";
    private const string SmallImagePlayKey = "play";
    private const string SmallImagePauseKey = "pause";

    private readonly AdbService _adb;
    private readonly ILogger<DiscordRpcService> _logger;
    private readonly string _clientId;
    private readonly object _gate = new();
    private CancellationTokenSource? _cts;
    private Task? _loop;
    private bool _enabled;
    private bool _connected;
    private string _lastKey = "";

    public bool Enabled
    {
        get { lock (_gate) { return _enabled; } }
    }

    public bool Connected
    {
        get { lock (_gate) { return _connected; } }
    }

    public string ClientId => _clientId;

    public bool Configured => !string.IsNullOrWhiteSpace(_clientId);

    public DiscordRpcService(AdbService adb, ILogger<DiscordRpcService> logger, Microsoft.Extensions.Configuration.IConfiguration config)
        : this(adb, logger, ResolveClientId(config), ResolveEnabled(config))
    {
    }

    internal DiscordRpcService(AdbService adb, ILogger<DiscordRpcService> logger, string clientId, bool enabled)
    {
        _adb = adb;
        _logger = logger;
        _clientId = clientId.Trim();
        _enabled = enabled && Configured;
    }

    public Task StartAsync(CancellationToken cancellationToken)
    {
        if (!Configured)
        {
            _logger.LogInformation("Discord Rich Presence is off: set Discord:ClientId in appsettings.json or SCRCPYBAR_DISCORD_CLIENT_ID.");
            return Task.CompletedTask;
        }

        _cts = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        _loop = Task.Run(() => LoopAsync(_cts.Token));
        _logger.LogInformation("Discord Rich Presence {State} (client {ClientId}).", _enabled ? "enabled" : "paused", _clientId);
        return Task.CompletedTask;
    }

    public async Task StopAsync(CancellationToken cancellationToken)
    {
        try
        {
            _cts?.Cancel();
        }
        catch
        {
        }

        if (_loop != null)
        {
            try
            {
                await _loop.WaitAsync(TimeSpan.FromSeconds(5), cancellationToken);
            }
            catch
            {
            }
        }
    }

    public void Dispose()
    {
        try
        {
            _cts?.Cancel();
            _cts?.Dispose();
        }
        catch
        {
        }
    }

    public void SetEnabled(bool enabled)
    {
        lock (_gate)
        {
            _enabled = enabled && Configured;
        }

        PersistEnabled(enabled);
    }

    private async Task LoopAsync(CancellationToken ct)
    {
        // The IPC pipe must stay open: Discord clears the activity as soon as
        // the client disconnects, so a connect-send-close cycle erases the
        // presence a moment after it appears.
        while (!ct.IsCancellationRequested)
        {
            bool enabled;
            lock (_gate)
            {
                enabled = _enabled;
            }

            if (!enabled)
            {
                SetConnected(false);
                _lastKey = "";
                await DelayAsync(TimeSpan.FromSeconds(5), ct);
                continue;
            }

            try
            {
                using var client = await ConnectAsync(ct);
                if (client == null)
                {
                    SetConnected(false);
                    await DelayAsync(TimeSpan.FromSeconds(10), ct);
                    continue;
                }

                using (client)
                {
                    if (!await HandshakeAsync(client, ct))
                    {
                        SetConnected(false);
                        await DelayAsync(TimeSpan.FromSeconds(10), ct);
                        continue;
                    }

                    SetConnected(true);
                    await ServeAsync(client, ct);
                    SetConnected(false);
                }
            }
            catch (OperationCanceledException)
            {
                return;
            }
            catch (Exception ex)
            {
                SetConnected(false);
                _logger.LogWarning("Discord presence loop failed: {Message}", ex.Message);
            }

            await DelayAsync(TimeSpan.FromSeconds(10), ct);
        }
    }

    private async Task ServeAsync(NamedPipeClientStream pipe, CancellationToken ct)
    {
        string lastSent = "";
        DateTime lastSendAt = DateTime.MinValue;

        while (!ct.IsCancellationRequested)
        {
            bool enabled;
            lock (_gate)
            {
                enabled = _enabled;
            }

            if (!enabled)
            {
                // Clear the activity before dropping the connection.
                await SendActivityAsync(pipe, EmptyTrack, ct);
                _lastKey = "";
                return;
            }

            TrackInfo track;
            try
            {
                track = await _adb.GetNowPlayingAsync();
            }
            catch (OperationCanceledException)
            {
                throw;
            }
            catch
            {
                await DelayAsync(TimeSpan.FromSeconds(5), ct);
                continue;
            }

            string key = PresenceKey(track);
            // Discord counts the progress itself from the sent start stamp and
            // freezes at the end stamp: while playing, re-send every 5s so the
            // bar re-syncs instead of sitting frozen at the track end.
            // Poll every 2s: the bridge cache is 0.8s, so a slower poll here
            // is what users feel as "lagging" progress.
            double resendAfter = track.IsPlaying ? 5 : 15;
            if (key != lastSent || DateTime.UtcNow - lastSendAt > TimeSpan.FromSeconds(resendAfter))
            {
                await SendActivityAsync(pipe, track, ct);
                lastSent = key;
                lastSendAt = DateTime.UtcNow;
                _lastKey = key;
                SetConnected(true);
            }

            await DelayAsync(TimeSpan.FromSeconds(2), ct);
        }
    }

    private static readonly TrackInfo EmptyTrack = new(false, false, "", "", "", false, "", "", 0, 0);

    private static async Task DelayAsync(TimeSpan delay, CancellationToken ct)
    {
        try
        {
            await Task.Delay(delay, ct);
        }
        catch (OperationCanceledException)
        {
            throw;
        }
    }

    private static string PresenceKey(TrackInfo track)
    {
        if (!track.Connected || !track.HasTrack)
        {
            return "idle";
        }

        // Coarse position bucket: steady playback re-sends on the 5s timer,
        // but a seek jumps the bucket and pushes an immediate update instead
        // of leaving Discord frozen on the pre-seek timestamp.
        return $"{track.Title}|{track.Artist}|{track.Album}|{track.IsPlaying}|{track.DurationMs / 15000}|{track.PositionMs / 5000}";
    }

    private static async Task<NamedPipeClientStream?> ConnectAsync(CancellationToken ct)
    {
        for (int i = 0; i < 10; i++)
        {
            var pipe = new NamedPipeClientStream(".", $"discord-ipc-{i}", PipeDirection.InOut, PipeOptions.Asynchronous);
            try
            {
                await pipe.ConnectAsync(1000, ct);
                return pipe;
            }
            catch
            {
                pipe.Dispose();
            }
        }

        return null;
    }

    private async Task<bool> HandshakeAsync(NamedPipeClientStream pipe, CancellationToken ct)
    {
        var payload = JsonSerializer.Serialize(new { v = ProtocolVersion, client_id = _clientId });
        await WriteFrameAsync(pipe, 0, payload, ct);

        // Bounded wait: without it a Discord that accepts the pipe but never sends
        // READY held this loop forever (no presence, no reconnect, no log).
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        timeout.CancelAfter(TimeSpan.FromSeconds(3));
        try
        {
            while (!timeout.IsCancellationRequested)
            {
                var (opcode, body) = await ReadFrameAsync(pipe, timeout.Token);
                if (opcode == 3)
                {
                    // PING must be answered with PONG or Discord drops the connection.
                    await WriteFrameAsync(pipe, 4, body, timeout.Token);
                    continue;
                }
                return opcode == 1;
            }
        }
        catch (OperationCanceledException) when (!ct.IsCancellationRequested)
        {
            _logger.LogWarning("Discord handshake timed out waiting for READY");
            return false;
        }
        return false;
    }

    private async Task SendActivityAsync(NamedPipeClientStream pipe, TrackInfo track, CancellationToken ct)
    {
        object? activity = BuildActivity(track);
        string nonce = Guid.NewGuid().ToString("N");
        var envelope = new
        {
            cmd = "SET_ACTIVITY",
            args = new
            {
                pid = Environment.ProcessId,
                activity
            },
            nonce
        };
        // Discord rejects explicit nulls ("timestamps must be an object"): drop them.
        // But the idle clear needs a literal "activity":null, so it keeps plain serialization.
        string payload = activity == null
            ? JsonSerializer.Serialize(envelope)
            : JsonSerializer.Serialize(envelope, JsonOptions);
        await WriteFrameAsync(pipe, 1, payload, ct);

        // Match the reply by nonce: PINGs and other frames may interleave, and treating
        // a foreign frame as the reply left every following read one frame behind.
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        timeout.CancelAfter(TimeSpan.FromSeconds(2));
        try
        {
            while (!timeout.IsCancellationRequested)
            {
                var reply = await ReadFrameAsync(pipe, timeout.Token);
                if (reply.Opcode == 3)
                {
                    // PING must be answered with PONG or Discord drops the connection.
                    await WriteFrameAsync(pipe, 4, reply.Body, timeout.Token);
                    continue;
                }
                if (reply.Opcode != 1 || !ReplyMatchesNonce(reply.Body, nonce))
                {
                    continue;
                }
                if (reply.Body.Contains("\"evt\":\"ERROR\"", StringComparison.Ordinal))
                {
                    _logger.LogWarning("Discord rejected SET_ACTIVITY: {Reply}", Truncate(reply.Body, 500));
                }
                return;
            }
        }
        catch (OperationCanceledException) when (!ct.IsCancellationRequested)
        {
            // Timed out, possibly mid-frame: bytes already consumed cannot be unread,
            // so the stream is no longer frame-aligned. Force a reconnect (the caller
            // loop tears the pipe down) instead of parsing the next frame from the
            // middle of this one.
            throw new InvalidOperationException("Discord SET_ACTIVITY reply timed out; reconnecting.");
        }
    }

    private static bool ReplyMatchesNonce(string body, string nonce)
    {
        try
        {
            using var doc = JsonDocument.Parse(body);
            if (!doc.RootElement.TryGetProperty("nonce", out var value))
            {
                // Older replies may not echo the nonce: accept a SET_ACTIVITY frame.
                return body.Contains("SET_ACTIVITY", StringComparison.Ordinal);
            }
            return value.ValueKind == JsonValueKind.String &&
                string.Equals(value.GetString(), nonce, StringComparison.Ordinal);
        }
        catch
        {
            return false;
        }
    }

    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        DefaultIgnoreCondition = System.Text.Json.Serialization.JsonIgnoreCondition.WhenWritingNull
    };

    private static object? BuildActivity(TrackInfo track)
    {
        if (!track.Connected || !track.HasTrack || string.IsNullOrWhiteSpace(track.Title))
        {
            return null;
        }

        string details = Truncate(track.Title.Trim(), 128);
        string artist = string.IsNullOrWhiteSpace(track.Artist) ? track.AppName : track.Artist;
        string state;
        if (track.IsPlaying)
        {
            state = Truncate($"▶ {artist}".Trim(), 128);
        }
        else
        {
            // Frozen "position / duration" in the status line: the numeric timer
            // below is derived from a single start-end range and cannot show two
            // different frozen numbers, so the full picture lives here instead.
            string pos = FormatMinSec(Math.Clamp(track.PositionMs / 1000, 0, Math.Max(0, track.DurationMs / 1000)));
            string dur = FormatMinSec(Math.Max(0, track.DurationMs / 1000));
            state = Truncate($"❚❚ {pos} / {dur} · {artist}".Trim(' ', '·'), 128);
        }
        if (string.IsNullOrWhiteSpace(state))
        {
            state = track.IsPlaying ? "Playing" : "Paused";
        }

        object? timestamps = null;
        if (track is { IsPlaying: true, DurationMs: > 0, PositionMs: >= 0 })
        {
            long now = DateTimeOffset.UtcNow.ToUnixTimeSeconds();
            long elapsed = Math.Clamp(track.PositionMs / 1000, 0, track.DurationMs / 1000);
            long start = now - elapsed;
            timestamps = new
            {
                start = start,
                end = start + Math.Max(1, track.DurationMs / 1000)
            };
        }
        // Paused: no timestamps at all, so there is no numeric timer to tick
        // or duplicate the frozen "position / duration" in the status line.
        // (An explicit null is rejected by Discord — WhenWritingNull drops it.)

        // Type 2 = "Listening to ScrcpyBar": music no longer fights the
        // detected game for the "Playing" slot, both show in the profile.
        return new
        {
            name = "ScrcpyBar",
            type = 2,
            details,
            state,
            timestamps,
            assets = new
            {
                large_image = LargeImageKey,
                large_text = Truncate(
                    string.IsNullOrWhiteSpace(track.Album) ? track.AppName : $"{track.Album} · {track.AppName}".Trim(' ', '·'),
                    128),
                small_image = track.IsPlaying ? SmallImagePlayKey : SmallImagePauseKey,
                small_text = track.IsPlaying ? "Playing" : "Paused"
            },
            instance = false
        };
    }

    private static string FormatMinSec(long totalSeconds)
    {
        if (totalSeconds < 0)
        {
            totalSeconds = 0;
        }

        return $"{totalSeconds / 60}:{totalSeconds % 60:00}";
    }

    private static string Truncate(string value, int max)
    {
        if (value.Length <= max)
        {
            return value;
        }

        return value[..Math.Max(0, max - 1)] + "…";
    }

    private static async Task WriteFrameAsync(Stream stream, int opcode, string json, CancellationToken ct)
    {
        byte[] body = Encoding.UTF8.GetBytes(json);
        byte[] header = new byte[8];
        BitConverter.GetBytes(opcode).CopyTo(header, 0);
        BitConverter.GetBytes(body.Length).CopyTo(header, 4);
        await stream.WriteAsync(header.AsMemory(0, 8), ct);
        await stream.WriteAsync(body.AsMemory(0, body.Length), ct);
        await stream.FlushAsync(ct);
    }

    private static async Task<(int Opcode, string Body)> ReadFrameAsync(Stream stream, CancellationToken ct)
    {
        byte[] header = await ReadExactAsync(stream, 8, ct);
        int opcode = BitConverter.ToInt32(header, 0);
        int length = BitConverter.ToInt32(header, 4);
        if (length < 0 || length > 1024 * 1024)
        {
            throw new InvalidOperationException("Discord IPC frame is too large.");
        }

        byte[] body = length == 0 ? Array.Empty<byte>() : await ReadExactAsync(stream, length, ct);
        return (opcode, Encoding.UTF8.GetString(body));
    }

    private static async Task<byte[]> ReadExactAsync(Stream stream, int count, CancellationToken ct)
    {
        byte[] buffer = new byte[count];
        int offset = 0;
        while (offset < count)
        {
            int read = await stream.ReadAsync(buffer.AsMemory(offset, count - offset), ct);
            if (read == 0)
            {
                throw new EndOfStreamException("Discord IPC closed the connection.");
            }

            offset += read;
        }

        return buffer;
    }

    private void SetConnected(bool connected)
    {
        lock (_gate)
        {
            _connected = connected;
        }
    }

    private void PersistEnabled(bool enabled)
    {
        try
        {
            string path = Path.Combine(AppPaths.EnsureDataDir(), "discord.json");
            string clientId = "";
            try
            {
                if (File.Exists(path))
                {
                    using var doc = JsonDocument.Parse(File.ReadAllText(path));
                    if (doc.RootElement.TryGetProperty("clientId", out var id) &&
                        id.ValueKind == JsonValueKind.String)
                    {
                        clientId = id.GetString() ?? "";
                    }
                }
            }
            catch
            {
            }

            File.WriteAllText(path, JsonSerializer.Serialize(new { enabled, clientId }));
        }
        catch
        {
        }
    }

    internal static string ResolveClientId(Microsoft.Extensions.Configuration.IConfiguration? config = null)
    {
        string env = Environment.GetEnvironmentVariable("SCRCPYBAR_DISCORD_CLIENT_ID") ?? "";
        if (!string.IsNullOrWhiteSpace(env))
        {
            return env.Trim();
        }

        string cfg = config?["Discord:ClientId"] ?? "";
        if (!string.IsNullOrWhiteSpace(cfg))
        {
            return cfg.Trim();
        }

        // discord.json must be consulted BEFORE the built-in default: with the default
        // checked first, a user-edited discord.json clientId could never take effect
        // (PersistEnabled even preserves the value it writes there).
        try
        {
            string path = Path.Combine(AppPaths.EnsureDataDir(), "discord.json");
            if (File.Exists(path))
            {
                using var doc = JsonDocument.Parse(File.ReadAllText(path));
                if (doc.RootElement.TryGetProperty("clientId", out var id) &&
                    id.ValueKind == JsonValueKind.String &&
                    !string.IsNullOrWhiteSpace(id.GetString()))
                {
                    return id.GetString()!.Trim();
                }
            }
        }
        catch
        {
        }

        if (!string.IsNullOrWhiteSpace(DefaultClientId))
        {
            return DefaultClientId;
        }

        return "";
    }

    internal static bool ResolveEnabled(Microsoft.Extensions.Configuration.IConfiguration? config = null)
    {
        string env = Environment.GetEnvironmentVariable("SCRCPYBAR_DISCORD_ENABLED") ?? "";
        if (env.Equals("0", StringComparison.OrdinalIgnoreCase) ||
            env.Equals("false", StringComparison.OrdinalIgnoreCase) ||
            env.Equals("off", StringComparison.OrdinalIgnoreCase))
        {
            return false;
        }

        if (config != null)
        {
            string cfg = config["Discord:Enabled"] ?? "";
            if (cfg.Equals("false", StringComparison.OrdinalIgnoreCase) ||
                cfg.Equals("0", StringComparison.OrdinalIgnoreCase) ||
                cfg.Equals("off", StringComparison.OrdinalIgnoreCase))
            {
                return false;
            }
        }

        try
        {
            string path = Path.Combine(AppPaths.EnsureDataDir(), "discord.json");
            if (File.Exists(path))
            {
                using var doc = JsonDocument.Parse(File.ReadAllText(path));
                if (doc.RootElement.TryGetProperty("enabled", out var enabled))
                {
                    return enabled.ValueKind switch
                    {
                        JsonValueKind.True => true,
                        JsonValueKind.False => false,
                        _ => true
                    };
                }
            }
        }
        catch
        {
        }

        return true;
    }
}
