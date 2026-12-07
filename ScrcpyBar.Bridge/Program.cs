using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;
using Microsoft.AspNetCore.Builder;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace ScrcpyBar.Bridge
{
    public static class Program
    {
        private static Mutex? _instanceMutex;

        [STAThread]
        public static void Main(string[] args)
        {
            var consoleMode = args.Any(a => a.Equals("--console", StringComparison.OrdinalIgnoreCase));

            _instanceMutex = new Mutex(true, "ScrcpyBar.Bridge.SingleInstance", out var granted);
            if (!granted)
            {
                if (consoleMode)
                {
                    AttachParentConsole();
                    Console.WriteLine("ScrcpyBar Bridge already running — check the tray icon.");
                    return;
                }

                MessageBox.Show(
                    "ScrcpyBar Bridge уже запущен — значок в трее рядом с часами.",
                    "ScrcpyBar",
                    MessageBoxButtons.OK,
                    MessageBoxIcon.Information);
                return;
            }

            try
            {
                var app = CreateApp(args);

                if (consoleMode)
                {
                    // Debug mode re-attaches the console it was launched from (start_bridge.bat).
                    AttachParentConsole();
                    app.Run();
                    return;
                }

                // Windowless mode: the app becomes a background service with a tray icon.
                // The host runs on a thread-pool task, the WinForms message loop owns the main thread.
                try
                {
                    Application.EnableVisualStyles();
                    Application.SetCompatibleTextRenderingDefault(false);
                }
                catch
                {
                }

                var hostStart = Task.Run(async () => await app.StartAsync());
                SetupResources.ExtractAll();
                Application.Run(new TrayApp(app, hostStart));
            }
            finally
            {
                try
                {
                    _instanceMutex?.ReleaseMutex();
                }
                catch
                {
                    // Another owner may have abandoned the mutex; releasing is best effort.
                }

                _instanceMutex?.Dispose();
            }
        }

        // LAN-mode bearer token: protects the bridge API on the local network.
        // Stored in %LOCALAPPDATA%\ScrcpyBar\lan.token (or SCRCPYBAR_LAN_TOKEN).
        private static string LoadOrCreateLanToken()
        {
            string env = Environment.GetEnvironmentVariable("SCRCPYBAR_LAN_TOKEN") ?? "";
            if (!string.IsNullOrWhiteSpace(env))
            {
                return env.Trim();
            }

            string tokenFile = Path.Combine(AppPaths.EnsureDataDir(), "lan.token");
            try
            {
                if (File.Exists(tokenFile))
                {
                    string existing = File.ReadAllText(tokenFile).Trim();
                    if (!string.IsNullOrWhiteSpace(existing))
                    {
                        return existing;
                    }
                }

                string generated = Convert.ToHexString(System.Security.Cryptography.RandomNumberGenerator.GetBytes(16)).ToLowerInvariant();
                File.WriteAllText(tokenFile, generated);
                return generated;
            }
            catch
            {
                return "";
            }
        }

        /// <summary>
        /// Hosts allowed to address the bridge: loopback names, IP literals (incl. LAN
        /// addresses used by the phone dashboard) and this machine's own names. A public
        /// hostname (DNS rebinding: evil.example rebound to 127.0.0.1) is rejected.
        /// </summary>
        private static bool IsAllowedBridgeHost(string? hostName)
        {
            if (string.IsNullOrWhiteSpace(hostName))
            {
                return false;
            }

            if (string.Equals(hostName, "localhost", StringComparison.OrdinalIgnoreCase))
            {
                return true;
            }

            if (System.Net.IPAddress.TryParse(hostName, out _))
            {
                return true;
            }

            if (string.Equals(hostName, Environment.MachineName, StringComparison.OrdinalIgnoreCase))
            {
                return true;
            }

            try
            {
                return string.Equals(hostName, System.Net.Dns.GetHostName(), StringComparison.OrdinalIgnoreCase);
            }
            catch
            {
                return false;
            }
        }

        private static bool TokenMatches(string expected, string? provided)
        {
            if (string.IsNullOrEmpty(expected) || string.IsNullOrEmpty(provided))
            {
                return false;
            }

            byte[] a = System.Text.Encoding.UTF8.GetBytes(expected);
            byte[] b = System.Text.Encoding.UTF8.GetBytes(provided);
            return System.Security.Cryptography.CryptographicOperations.FixedTimeEquals(a, b);
        }

        private static WebApplication CreateApp(string[] args)
        {
            var builder = WebApplication.CreateBuilder(args);

            // Everything the tray-less WinExe cannot see in a console window lands in the log file.
            builder.Logging.AddProvider(new FileLoggerProvider());


            // Configure port: 39281 (dedicated port for ScrcpyBar).
            // Default is localhost-only. Pass --lan to listen on all interfaces
            // so phones/tablets on the same Wi-Fi can open the dashboard.
            var lanMode = args.Any(a => a.Equals("--lan", StringComparison.OrdinalIgnoreCase));
            builder.WebHost.UseUrls(lanMode ? "http://0.0.0.0:39281" : "http://127.0.0.1:39281");

builder.Services.AddSingleton<AdbService>();
builder.Services.AddSingleton<LyricsService>();
builder.Services.AddSingleton<DiscordRpcService>();
builder.Services.AddHostedService(sp => sp.GetRequiredService<DiscordRpcService>());
builder.Services.AddHostedService<SmtcSyncService>();
builder.Services.AddHostedService<LyricsWarmupService>();

            // Deliberately no CORS: the browser dashboard is same-origin and the
            // widget is a native HttpClient. AllowAnyOrigin would let any website
            // the user visits drive the phone through the user's browser.
            var app = builder.Build();

            // Cross-site browser guard (loopback AND lan mode). The loopback API carries
            // no token, and "no CORS" only stops pages from READING responses - a no-cors
            // POST or an auto-submitted form still drives the phone. Native clients
            // (Game Bar widget, tray ping) send neither Origin nor Sec-Fetch-Site.
            app.Use(async (context, next) =>
            {
                var request = context.Request;
                string requestPath = request.Path.Value ?? "";
                string? hostName = request.Host.Host;

                if (!IsAllowedBridgeHost(hostName))
                {
                    context.Response.StatusCode = StatusCodes.Status400BadRequest;
                    await context.Response.WriteAsJsonAsync(new { ok = false, error = "unrecognized host" });
                    return;
                }

                if (requestPath.StartsWith("/api", StringComparison.Ordinal))
                {
                    string origin = request.Headers["Origin"].ToString();
                    if (!string.IsNullOrEmpty(origin) &&
                        Uri.TryCreate(origin, UriKind.Absolute, out var originUri) &&
                        !string.Equals(originUri.Host, hostName, StringComparison.OrdinalIgnoreCase))
                    {
                        context.Response.StatusCode = StatusCodes.Status403Forbidden;
                        await context.Response.WriteAsJsonAsync(new { ok = false, error = "cross-origin request rejected" });
                        return;
                    }

                    string secFetchSite = request.Headers["Sec-Fetch-Site"].ToString();
                    if (string.Equals(secFetchSite, "cross-site", StringComparison.OrdinalIgnoreCase))
                    {
                        context.Response.StatusCode = StatusCodes.Status403Forbidden;
                        await context.Response.WriteAsJsonAsync(new { ok = false, error = "cross-site request rejected" });
                        return;
                    }
                }

                await next();
            });

            string lanToken = lanMode ? LoadOrCreateLanToken() : "";

            if (lanMode)
            {
                app.Logger.LogInformation("LAN mode: dashboard available at:");
                app.Logger.LogInformation("  http://127.0.0.1:39281  (this PC)");
                // Never log the full token or token-bearing URLs: bridge.log is the file
                // users paste into bug reports.
                app.Logger.LogInformation("  LAN token: {TokenHint} (full value in {TokenPath})",
                    string.IsNullOrEmpty(lanToken) ? "(disabled - set SCRCPYBAR_LAN_TOKEN)" : lanToken[..Math.Min(6, lanToken.Length)] + "\u2026",
                    Path.Combine(AppPaths.EnsureDataDir(), "lan.token"));
                try
                {
                    foreach (var ip in System.Net.Dns.GetHostEntry(System.Net.Dns.GetHostName()).AddressList)
                    {
                        if (ip.AddressFamily == System.Net.Sockets.AddressFamily.InterNetwork)
                        {
                            app.Logger.LogInformation("  http://" + ip + ":39281/ (append ?token=... from lan.token)");
                        }
                    }
                }
                catch (Exception ex)
                {
                    app.Logger.LogWarning("Could not list LAN addresses: " + ex.Message);
                }
            }

// LAN mode: API calls from a non-loopback address must carry the bearer token
// (Authorization: Bearer, X-ScrcpyBar-Token, or ?token=). The dashboard shell
// at "/" is served without a token so the user can paste it once; JS then
// sends it in a header (localStorage or ?token= in the URL).
if (lanMode)
{
    app.Use(async (context, next) =>
    {
        string path = context.Request.Path.Value ?? "";
        bool isDashboardShell = path == "/";
        // Read-only subresources the browser loads without a custom header (cover img,
        // PWA manifest/icons) must not 401 or the LAN dashboard loses its artwork.
        // Everything state-changing still requires the token.
        bool isPublicRead = context.Request.Method == "GET" &&
            (path == "/manifest.webmanifest" || path == "/icon-192.png" || path == "/icon-512.png" || path == "/api/cover");
        var remote = context.Connection.RemoteIpAddress;
        // Fail closed: a null remote address (future transports) is NOT loopback.
        bool isLoopback = remote != null && System.Net.IPAddress.IsLoopback(remote);
        if (isLoopback || isDashboardShell || isPublicRead)
        {
            await next();
            return;
        }

        string? provided = null;
        var auth = context.Request.Headers.Authorization.ToString();
        if (!string.IsNullOrEmpty(auth) && auth.StartsWith("Bearer ", StringComparison.OrdinalIgnoreCase))
        {
            provided = auth["Bearer ".Length..].Trim();
        }

        if (string.IsNullOrEmpty(provided))
        {
            provided = context.Request.Headers["X-ScrcpyBar-Token"].ToString();
        }

        if (string.IsNullOrEmpty(provided) && context.Request.Query.TryGetValue("token", out var q))
        {
            provided = q.ToString();
        }

        if (!TokenMatches(lanToken, provided))
        {
            context.Response.StatusCode = StatusCodes.Status401Unauthorized;
            await context.Response.WriteAsJsonAsync(new { ok = false, error = "LAN token required" });
            return;
        }

        await next();
    });
}

app.UseStaticFiles();

// API Endpoints
app.MapGet("/api/track", async (AdbService adb) =>
{
    var track = await adb.GetNowPlayingAsync();
    return Results.Ok(track);
});

app.MapPost("/api/play-pause", async (AdbService adb, HttpContext ctx) =>
{
    await adb.PlayPauseAsync();
    await Task.Delay(350, ctx.RequestAborted);
    var track = await adb.GetNowPlayingAsync(forceRefresh: true);
    return Results.Ok(track);
});

app.MapPost("/api/like", async (bool? value, AdbService adb, HttpContext ctx) =>
{
    bool want = value ?? !(await adb.GetNowPlayingAsync()).IsLiked.GetValueOrDefault(false);
    bool applied = await adb.LikeAsync(want);
    await Task.Delay(350, ctx.RequestAborted);
    var track = await adb.GetNowPlayingAsync(forceRefresh: true);
    return Results.Ok(new { ok = applied, track });
});

app.MapPost("/api/next", async (AdbService adb, HttpContext ctx) =>
{
    await adb.NextTrackAsync();
    await Task.Delay(250, ctx.RequestAborted); // Small grace period for Android to update session
    var track = await adb.GetNowPlayingAsync(forceRefresh: true);
    return Results.Ok(track);
});

app.MapPost("/api/prev", async (AdbService adb, HttpContext ctx) =>
{
    await adb.PreviousTrackAsync();
    await Task.Delay(250, ctx.RequestAborted);
    var track = await adb.GetNowPlayingAsync(forceRefresh: true);
    return Results.Ok(track);
});

app.MapPost("/api/seek", async (int? seconds, AdbService adb, HttpContext ctx) =>
{
    int delta = Math.Clamp(seconds ?? 5, -300, 300);
    await adb.SeekRelativeAsync(delta);
    await Task.Delay(250, ctx.RequestAborted);
    var track = await adb.GetNowPlayingAsync(forceRefresh: true);
    return Results.Ok(track);
});

app.MapPost("/api/rewind", async (AdbService adb, HttpContext ctx) =>
{
    await adb.SeekRelativeAsync(-5);
    await Task.Delay(250, ctx.RequestAborted);
    var track = await adb.GetNowPlayingAsync(forceRefresh: true);
    return Results.Ok(track);
});

app.MapPost("/api/fast-forward", async (AdbService adb, HttpContext ctx) =>
{
    await adb.SeekRelativeAsync(5);
    await Task.Delay(250, ctx.RequestAborted);
    var track = await adb.GetNowPlayingAsync(forceRefresh: true);
    return Results.Ok(track);
});

app.MapPost("/api/seek-position", async (long positionMs, long durationMs, AdbService adb, HttpContext ctx) =>
{
    if (positionMs < 0 || durationMs < 0)
    {
        return Results.BadRequest(new { ok = false, error = "positionMs/durationMs must be >= 0" });
    }

    if (durationMs > 0)
    {
        positionMs = Math.Clamp(positionMs, 0, durationMs);
    }

    bool applied = await adb.SeekToPositionAsync(positionMs, durationMs);
    await Task.Delay(250, ctx.RequestAborted);
    var track = await adb.GetNowPlayingAsync(forceRefresh: true);
    return Results.Ok(new { ok = applied, track });
});

app.MapGet("/api/cover", async (AdbService adb) =>
{
    var track = await adb.GetNowPlayingAsync();
    if (!track.HasTrack || string.IsNullOrWhiteSpace(track.AlbumArtPath))
    {
        return Results.NotFound();
    }

    string contentType = Path.GetExtension(track.AlbumArtPath).Equals(".png", StringComparison.OrdinalIgnoreCase)
        ? "image/png"
        : "image/jpeg";
    try
    {
        // Open directly: no File.Exists -> File() TOCTOU window.
        var stream = new FileStream(track.AlbumArtPath, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
        return Results.Stream(stream, contentType);
    }
    catch (FileNotFoundException)
    {
        return Results.NotFound();
    }
    catch (DirectoryNotFoundException)
    {
        return Results.NotFound();
    }
});

app.MapGet("/manifest.webmanifest", () => Results.Json(new
{
    name = "Scrcpy Bar",
    short_name = "ScrcpyBar",
    start_url = "/",
    display = "standalone",
    background_color = "#0a0e14",
    theme_color = "#16a34a",
    icons = new[]
    {
        new { src = "/icon-192.png", sizes = "192x192", type = "image/png" },
        new { src = "/icon-512.png", sizes = "512x512", type = "image/png" },
    },
}));

app.MapGet("/icon-192.png", () => IconOr404(192));
app.MapGet("/icon-512.png", () => IconOr404(512));

app.MapGet("/api/lyrics", async (AdbService adb, LyricsService lyrics, bool? refresh, string? title, string? artist, long? durationMs, string? lang) =>
{
    // The widget sends the track it is showing: at a track switch the bridge's cached
    // "now playing" can still be the previous song, and unscoped lookups returned lyrics
    // of the wrong track with a "not found" status.
    TrackInfo track;
    if (!string.IsNullOrWhiteSpace(title))
    {
        // Title-scoped lookup is independent of the phone: build the track from the
        // supplied fields. Copying them onto the cached (possibly disconnected or
        // previous) track made this answer "no track" and could reuse its artist.
        track = new TrackInfo(
            Connected: false,
            HasTrack: true,
            Title: title,
            Artist: artist ?? "",
            Album: "",
            IsPlaying: false,
            PackageName: "",
            AppName: "",
            VolumeCurrent: 0,
            VolumeMax: 15)
        {
            DurationMs = durationMs ?? 0
        };
    }
    else
    {
        track = await adb.GetNowPlayingAsync();
    }

    if (!track.HasTrack || string.IsNullOrWhiteSpace(track.Title))
    {
        return Results.Ok(new { ok = false, reason = "no track", lines = Array.Empty<object>() });
    }

    var result = await lyrics.GetAsync(track.Title, track.Artist, track.DurationMs, refresh == true, lang);
    return Results.Ok(new
    {
        ok = result.Found,
        instrumental = result.Instrumental,
        synced = result.Lines.Count > 0,
        plain = result.Plain,
        source = result.Source,
        version = result.Version,
        // Tab separated "timeMs<TAB>text" per line. The widget parses this with a plain string
        // split because the WinRT JSON projection cannot walk a JSON array.
        linesText = string.Join("\n", result.Lines.Select(line => $"{line.TimeMs}\t{line.Text}")),
        lines = result.Lines.Select(line => new
        {
            timeMs = line.TimeMs,
            text = line.Text,
            words = line.Words.Select(word => new { t = word.TimeMs, e = word.EndMs, text = word.Text })
        })
    });
});

app.MapPost("/api/vol-up", async (AdbService adb, HttpContext ctx) =>
{
    await adb.VolumeUpAsync();
    await Task.Delay(100, ctx.RequestAborted);
    var track = await adb.GetNowPlayingAsync(forceRefresh: true);
    return Results.Ok(track);
});

app.MapPost("/api/vol-down", async (AdbService adb, HttpContext ctx) =>
{
    await adb.VolumeDownAsync();
    await Task.Delay(100, ctx.RequestAborted);
    var track = await adb.GetNowPlayingAsync(forceRefresh: true);
    return Results.Ok(track);
});

app.MapPost("/api/volume", async (int? level, AdbService adb, HttpContext ctx) =>
{
    if (level.HasValue)
    {
        if (level.Value < 0 || level.Value > 15)
        {
            return Results.BadRequest(new { ok = false, error = "level must be 0..15" });
        }

        await adb.SetVolumeAsync(level.Value);
        await Task.Delay(100, ctx.RequestAborted);
    }
    var track = await adb.GetNowPlayingAsync(forceRefresh: true);
    return Results.Ok(track);
});

app.MapGet("/api/discord", (DiscordRpcService discord) => Results.Ok(new
{
    configured = discord.Configured,
    enabled = discord.Enabled,
    connected = discord.Connected,
    clientId = discord.ClientId
}));

app.MapPost("/api/discord", (bool? enabled, DiscordRpcService discord) =>
{
    if (!discord.Configured)
    {
        return Results.BadRequest(new { ok = false, error = "Discord client ID is not configured" });
    }

    discord.SetEnabled(enabled ?? !discord.Enabled);
    return Results.Ok(new { ok = true, enabled = discord.Enabled });
});

// HTML Web Dashboard
app.MapGet("/", () => Results.Content(GetHtmlDashboard(), "text/html; charset=utf-8"));

return app;
        }

    private static readonly Dictionary<int, byte[]> _icons = new();

    /// <summary>App icons for the PWA manifest, resized once from the embedded logo.</summary>
    private static IResult IconOr404(int size)
    {
        lock (_icons)
        {
            if (_icons.TryGetValue(size, out var png))
            {
                return Results.Bytes(png, "image/png");
            }
        }

        // Render outside the lock: GDI work must not block other icon requests.
        byte[]? rendered = RenderIcon(size);
        if (rendered == null)
        {
            return Results.NotFound();
        }

        lock (_icons)
        {
            _icons[size] = rendered;
            return Results.Bytes(rendered, "image/png");
        }
    }

    private static byte[]? RenderIcon(int size)
    {
        try
        {
            using var stream = Assembly.GetExecutingAssembly().GetManifestResourceStream("applogo.png");
            if (stream == null)
            {
                return null;
            }
            using var src = new Bitmap(stream);
            using var dst = new Bitmap(size, size);
            using var graphics = Graphics.FromImage(dst);
            graphics.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic;
            graphics.DrawImage(src, 0, 0, size, size);
            using var output = new MemoryStream();
            dst.Save(output, ImageFormat.Png);
            return output.ToArray();
        }
        catch
        {
            return null;
        }
    }

    static string GetHtmlDashboard() => """
<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<meta name="theme-color" content="#0a0e14">
<meta name="mobile-web-app-capable" content="yes">
<meta name="apple-mobile-web-app-capable" content="yes">
<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">
<link rel="manifest" href="/manifest.webmanifest">
<link rel="icon" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24'%3E%3Cpath fill='%2316a34a' d='M12 3v10.55c-.59-.34-1.27-.55-2-.55-2.21 0-4 1.79-4 4s1.79 4 4 4 4-1.79 4-4V7h4V3h-6z'/%3E%3C/svg%3E">
<title>Scrcpy Bar</title>
<style>
:root { color-scheme: dark; --bg: #0a0e14; --card: rgba(20, 26, 38, 0.82); --line: rgba(255, 255, 255, 0.09); --green: #16a34a; --green-hi: #4ade80; --txt: #f3f4f6; --mut: #9ca3af; }
* { box-sizing: border-box; margin: 0; padding: 0; font-family: system-ui, 'Segoe UI', Roboto, sans-serif; -webkit-user-select: none; user-select: none; }
body { background: var(--bg); background-image: radial-gradient(120px 120px at 15% 10%, rgba(22, 163, 74, 0.25), transparent), radial-gradient(160px 160px at 85% 90%, rgba(74, 222, 128, 0.12), transparent); min-height: 100vh; display: flex; align-items: center; justify-content: center; padding: 12px; color: var(--txt); }
.card { width: 100%; max-width: 300px; background: var(--card); backdrop-filter: blur(20px); -webkit-backdrop-filter: blur(20px); border: 1px solid var(--line); border-radius: 16px; padding: 14px; display: flex; flex-direction: column; gap: 10px; box-shadow: 0 12px 32px rgba(0, 0, 0, 0.5); }
.top { display: flex; align-items: center; justify-content: space-between; }
.brand { display: flex; align-items: center; gap: 6px; font-size: 11px; font-weight: 700; letter-spacing: 1px; text-transform: uppercase; color: var(--mut); }
.dot { width: 7px; height: 7px; border-radius: 50%; background: #ef4444; box-shadow: 0 0 6px #ef4444; }
.dot.on { background: #22c55e; box-shadow: 0 0 6px #22c55e; }
.st { font-size: 11px; color: var(--mut); }
.hero { display: flex; align-items: center; gap: 10px; min-height: 52px; }
.art { width: 52px; height: 52px; border-radius: 10px; flex-shrink: 0; background: linear-gradient(135deg, #1e293b, #0f172a); border: 1px solid var(--line); display: flex; align-items: center; justify-content: center; overflow: hidden; }
.art svg { width: 24px; height: 24px; fill: var(--mut); }
.art img { width: 100%; height: 100%; object-fit: cover; display: none; }
.art.has-art svg { display: none; }
.art.has-art img { display: block; }
.art.playing svg { fill: var(--green-hi); animation: pulse 2s infinite ease-in-out; }
@keyframes pulse { 0%, 100% { transform: scale(1); } 50% { transform: scale(1.1); } }
.meta { overflow: hidden; flex: 1; min-width: 0; }
.title { font-size: 14px; font-weight: 700; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.artist { font-size: 12px; color: var(--mut); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.app { font-size: 10px; color: var(--green-hi); text-transform: uppercase; font-weight: 700; letter-spacing: 0.5px; }
.prog { height: 14px; display: flex; align-items: center; cursor: pointer; }
.bar { height: 3px; flex: 1; background: rgba(255, 255, 255, 0.12); border-radius: 99px; overflow: hidden; }
.fill { height: 100%; width: 0; background: linear-gradient(90deg, var(--green), var(--green-hi)); border-radius: 99px; }
.times { display: flex; justify-content: space-between; font-size: 10px; color: var(--mut); margin-top: -6px; }
.row { display: flex; align-items: center; justify-content: center; gap: 10px; }
.btn { width: 36px; height: 36px; border-radius: 50%; border: 1px solid var(--line); background: rgba(255, 255, 255, 0.06); color: var(--txt); cursor: pointer; display: flex; align-items: center; justify-content: center; transition: transform 0.15s, background 0.15s; outline: none; }
.btn:hover { background: rgba(255, 255, 255, 0.14); transform: scale(1.07); }
.btn:active { transform: scale(0.93); }
.btn svg { width: 16px; height: 16px; fill: currentColor; }
.play { width: 46px; height: 46px; background: var(--green); border-color: rgba(255, 255, 255, 0.2); box-shadow: 0 3px 14px rgba(22, 163, 74, 0.45); }
.play:hover { background: #15803d; }
.play svg { width: 20px; height: 20px; }
.like.liked { color: #f87171; border-color: rgba(248, 113, 113, 0.4); }
.like.liked svg { fill: #f87171; }
.bot { display: flex; align-items: center; justify-content: space-between; font-size: 10px; color: var(--mut); border-top: 1px solid rgba(255, 255, 255, 0.06); padding-top: 8px; }
.vol { display: flex; align-items: center; gap: 6px; flex: 1; margin-left: 8px; }
.vol input[type=range] { flex: 1; accent-color: var(--green); height: 14px; cursor: pointer; }
.vol span { min-width: 18px; text-align: right; }
.lyr-wrap { border-top: 1px solid rgba(255, 255, 255, 0.06); padding-top: 8px; display: flex; flex-direction: column; gap: 6px; }
.lyr-head { display: flex; justify-content: space-between; align-items: center; font-size: 10px; color: var(--mut); }
.lyr-box { max-height: 180px; overflow-y: auto; font-size: 12px; line-height: 1.7; scrollbar-width: thin; overscroll-behavior: contain; }
.lyr-line { color: var(--mut); white-space: pre-wrap; padding: 1px 6px; border-radius: 6px; }
.lyr-line.cur { color: #fff; font-weight: 700; background: rgba(22, 163, 74, 0.18); }
.lyr-plain { color: var(--mut); white-space: pre-wrap; }
.lyr-empty { color: var(--mut); font-size: 11px; }
.lyr-jump { background: rgba(22, 163, 74, 0.25); border: 1px solid rgba(74, 222, 128, 0.4); border-radius: 99px; color: #fff; font-size: 10px; padding: 2px 10px; cursor: pointer; display: none; }
.lyr-ru { background: rgba(255, 255, 255, 0.06); border: 1px solid var(--line); border-radius: 99px; color: var(--mut); font-size: 10px; padding: 2px 10px; cursor: pointer; display: inline-block; }
.ghost-off { opacity: 0.45; }
@media (max-width: 420px) {
  body { padding: 8px; align-items: flex-start; }
  .card { max-width: 100%; border-radius: 14px; }
  .btn { width: 44px; height: 44px; }
  .btn svg { width: 19px; height: 19px; }
  .play { width: 56px; height: 56px; }
  .play svg { width: 24px; height: 24px; }
  .title { font-size: 15px; }
  .art { width: 56px; height: 56px; }
  .lyr-box { max-height: 42vh; font-size: 13px; }
}
</style>
</head>
<body>
<div class="card">
<div class="top"><div class="brand"><span class="dot" id="statusDot"></span>Scrcpy Bar</div><span class="st" id="statusText">...</span></div>
<div class="hero">
<div class="art" id="artBox"><svg viewBox="0 0 24 24"><path d="M12 3v10.55c-.59-.34-1.27-.55-2-.55-2.21 0-4 1.79-4 4s1.79 4 4 4 4-1.79 4-4V7h4V3h-6z"/></svg><img id="coverImg" alt=""></div>
<div class="meta"><div class="title" id="trackTitle">Загрузка...</div><div class="artist" id="trackArtist">Ожидание данных</div><div class="app" id="trackApp"></div></div>
</div>
<div><div class="prog" id="progBar" title="Перемотать"><div class="bar"><div class="fill" id="progFill"></div></div></div><div class="times"><span id="posTime">0:00</span><span id="durTime">0:00</span></div></div>
<div class="row">
<button class="btn" onclick="control('prev')" title="Назад"><svg viewBox="0 0 24 24"><path d="M6 6h2v12H6zm3.5 6l8.5 6V6z"/></svg></button>
<button class="btn play" onclick="control('play-pause')" title="Пауза / играть"><svg id="playIcon" viewBox="0 0 24 24"><path d="M8 5v14l11-7z"/></svg></button>
<button class="btn" onclick="control('next')" title="Вперед"><svg viewBox="0 0 24 24"><path d="M6 18l8.5-6L6 6v12zM16 6v12h2V6h-2z"/></svg></button>
<button class="btn like" id="likeBtn" onclick="toggleLike()" title="Нравится" style="display:none"><svg viewBox="0 0 24 24"><path d="M12 21.35l-1.45-1.32C5.4 15.36 2 12.28 2 8.5 2 5.42 4.42 3 7.5 3c1.74 0 3.41.81 4.5 2.09C13.09 3.81 14.76 3 16.5 3 19.58 3 22 5.42 22 8.5c0 3.78-3.4 6.86-8.55 11.54L12 21.35z"/></svg></button>
<button class="btn" id="lyrBtn" onclick="toggleLyrics()" title="Текст песни"><svg viewBox="0 0 24 24"><path d="M4 5h16v2H4zm0 4h16v2H4zm0 4h10v2H4zm0 4h10v2H4z"/></svg></button>
</div>
<div class="lyr-wrap" id="lyrWrap">
<div class="lyr-head"><span>Текст песни</span><span><span id="lyrSrc"></span> <button class="lyr-ru" id="lyrRuBtn" onclick="toggleRuLyric()">RU</button> <button class="lyr-jump" id="lyrJump" onclick="jumpToCurrent()">▼ к строке</button></span></div>
<div class="lyr-box" id="lyrBox"><div class="lyr-empty">загрузка...</div></div>
</div>
<div class="bot"><span>USB &middot; ADB &middot; <span id="dashVer"></span></span><div class="vol"><input type="range" id="volSlider" min="0" max="15" step="1" value="0" title="Громкость"><span id="volLevel">–</span></div></div>
</div>
<script>
let isPlaying = false, isLiked = null, posMs = 0, durMs = 0, stampMs = 0, coverKey = '';
let lyrLines = [], lyrKey = '', lyrIdx = -1, lyrFollow = true, lyrAutoTarget = -1, lyrLastTop = -1, lyrAbort = null, lyrLoadingAt = 0, lyrRu = false;
const LAN_TOKEN = (() => {
    try {
        const urlToken = new URLSearchParams(location.search).get('token');
        if (urlToken) { localStorage.setItem('scrcpybarToken', urlToken); return urlToken; }
        return localStorage.getItem('scrcpybarToken') || '';
    } catch (e) { return ''; }
})();
const H = LAN_TOKEN ? { 'X-ScrcpyBar-Token': LAN_TOKEN } : {};
try { if (localStorage.getItem('lyrRu') === '1') lyrRu = true; } catch (e) {}
function toggleRuLyric() {
    lyrRu = !lyrRu;
    try { localStorage.setItem('lyrRu', lyrRu ? '1' : '0'); } catch (e) {}
    $('lyrRuBtn').style.opacity = lyrRu ? '1' : '0.45';
    lyrKey = '';
    loadLyrics();
}
try { if (localStorage.getItem('lyr') === '0') { document.getElementById('lyrWrap').style.display = 'none'; document.getElementById('lyrBtn').classList.add('ghost-off'); } } catch (e) {}
try { if (localStorage.getItem('lyrRu') === '1') document.getElementById('lyrRuBtn').style.opacity = '1'; else document.getElementById('lyrRuBtn').style.opacity = '0.45'; } catch (e) {}
function toggleLyrics() {
    const w = document.getElementById('lyrWrap');
    const hidden = w.style.display === 'none';
    w.style.display = hidden ? 'flex' : 'none';
    document.getElementById('lyrBtn').classList.toggle('ghost-off', !hidden);
    try { localStorage.setItem('lyr', hidden ? '1' : '0'); } catch (e) {}
}
document.getElementById('lyrBox').addEventListener('scroll', () => {
    // Our own smooth scrolls fire scroll events too. They always move toward
    // the follow target, so only a scroll that moves away (or stalls off it)
    // means the user took over — no time windows, nothing to mistime.
    const box = $('lyrBox');
    const top = box.scrollTop;
    if (Math.abs(top - lyrAutoTarget) <= 2) { lyrLastTop = top; return; }
    const closing = lyrLastTop >= 0 && Math.abs(top - lyrAutoTarget) < Math.abs(lyrLastTop - lyrAutoTarget) - 1;
    lyrLastTop = top;
    if (!closing) lyrFollow = false;
}, { passive: true });
function lineTop(el) {
    // offsetTop is relative to the offsetParent (here: way above the box),
    // so it cannot drive box.scrollTop. Measure against the box itself.
    const box = $('lyrBox');
    return el.getBoundingClientRect().top - box.getBoundingClientRect().top + box.scrollTop;
}
function followLine(el, instant) {
    const box = $('lyrBox');
    const target = lineTop(el) - box.clientHeight / 2 + el.clientHeight / 2;
    lyrAutoTarget = target;
    box.scrollTo({ top: target, behavior: instant ? 'auto' : 'smooth' });
}
function jumpToCurrent() {
    const ch = $('lyrBox').children;
    lyrFollow = true;
    if (lyrIdx >= 0 && ch[lyrIdx]) followLine(ch[lyrIdx], true);
    updateJumpBtn();
}
function updateJumpBtn() {
    const box = $('lyrBox'), btn = $('lyrJump'), ch = box.children;
    const el = lyrIdx >= 0 ? ch[lyrIdx] : null;
    let out = false;
    if (el) {
        const r = el.getBoundingClientRect(), b = box.getBoundingClientRect();
        out = r.top < b.top - 1 || r.bottom > b.bottom + 1;
    }
    btn.style.display = out ? 'inline-block' : 'none';
}
async function loadLyrics() {
    const box = $('lyrBox');
    if (lyrAbort) { try { lyrAbort.abort(); } catch (e) {} }
    lyrAbort = new AbortController();
    lyrLoadingAt = Date.now();
    try {
        const res = await fetch('/api/lyrics' + (lyrRu ? '?lang=ru' : ''), { signal: lyrAbort.signal, headers: H });
        if (!res.ok) throw 0;
        const d = await res.json();
        $('lyrSrc').innerText = d.source ? '· ' + d.source : '';
        box.innerHTML = '';
        lyrLines = [];
        lyrIdx = -1;
        lyrFollow = true;
        // Clearing the box snaps scrollTop to 0 and fires a scroll event:
        // aim the target there upfront so the reset is not mistaken for the user.
        lyrAutoTarget = 0;
        lyrLastTop = -1;
        if (d.synced && d.lines && d.lines.length) {
            lyrLines = d.lines;
            d.lines.forEach(l => {
                const div = document.createElement('div');
                div.className = 'lyr-line';
                div.textContent = (l.text ?? l.Text) || '';
                box.appendChild(div);
            });
        } else if (d.plain) {
            d.plain.split('\n').forEach(t => {
                const div = document.createElement('div');
                div.className = 'lyr-plain';
                div.textContent = t;
                box.appendChild(div);
            });
        } else {
            box.innerHTML = '<div class="lyr-empty">текста нет</div>';
        }
    } catch (e) {
        if (e && e.name === 'AbortError') return; // superseded by a newer track, not a failure
        box.innerHTML = '<div class="lyr-empty">текста нет</div>';
        lyrLines = [];
        lyrIdx = -1;
    }
}
const $ = id => document.getElementById(id);
window.__lyrState = () => ({ idx: lyrIdx, follow: lyrFollow, lines: lyrLines.length });
$('dashVer').innerText = 'v1.0.0';
const fmt = ms => { if (!ms || ms < 0) ms = 0; const s = Math.floor(ms / 1000); return Math.floor(s / 60) + ':' + String(s % 60).padStart(2, '0'); };
const curPos = () => posMs + (isPlaying ? Date.now() - stampMs : 0);
async function updateTrack() {
    try {
        const res = await fetch('/api/track', { headers: H });
        if (!res.ok) { const err = new Error('http'); err.status = res.status; throw err; }
        applyData(await res.json());
        // Self-heal: if a lookup hung or died while the page stayed open, retry.
        if (lyrLines.length === 0 && !$('lyrBox').querySelector('.lyr-line,.lyr-plain')
            && Date.now() - lyrLoadingAt > 10000) loadLyrics();
    } catch (e) {
        $('statusDot').className = 'dot';
        $('statusText').innerText = 'офлайн';
        if (e && e.status === 401 && !window.__tokenPrompted) {
            window.__tokenPrompted = true;
            const t = prompt('LAN mode: введи токен моста (из %LOCALAPPDATA%\\ScrcpyBar\\lan.token):');
            if (t) { try { localStorage.setItem('scrcpybarToken', t); location.reload(); } catch (err) {} }
        }
    }
}
function applyData(d) {
    const dot = $('statusDot');
    if (!d.connected) {
        dot.className = 'dot';
        $('statusText').innerText = 'нет телефона';
        $('trackTitle').innerText = 'Телефон не подключен';
        $('trackArtist').innerText = d.message || 'Включи отладку по USB';
        $('trackApp').innerText = '';
        $('posTime').innerText = '0:00'; $('durTime').innerText = '0:00'; $('progFill').style.width = '0';
        $('artBox').classList.remove('playing');
        return;
    }
    dot.className = 'dot on';
    $('statusText').innerText = 'онлайн';
    $('trackTitle').innerText = d.title || 'Нет трека';
    const norm = s => (s || '').toLowerCase().replace(/ё/g, 'е').replace(/[^a-zа-я0-9]/gi, '');
    const artist = d.artist || (d.hasTrack ? '' : 'Запусти музыку на телефоне');
    // The phone sometimes duplicates the title into the artist (channel name
    // instead of a performer) — showing it twice is just noise.
    $('trackArtist').innerText = norm(artist) && norm(artist) === norm(d.title) ? '' : artist;
    $('trackApp').innerText = d.appName || d.packageName || '';
    isPlaying = !!d.isPlaying;
    $('artBox').classList.toggle('playing', isPlaying);
    $('playIcon').innerHTML = isPlaying ? '<path d="M6 19h4V5H6v14zm8-14v14h4V5h-4z"/>' : '<path d="M8 5v14l11-7z"/>';
    if (d.volumeCurrent !== undefined) {
        $('volLevel').innerText = d.volumeCurrent;
        const sl = $('volSlider');
        if (document.activeElement !== sl) {
            const v = +d.volumeCurrent || 0;
            if (v > +sl.max) sl.max = v;
            sl.value = v;
        }
    }
    posMs = (d.positionMs ?? d.PositionMs) || 0;
    durMs = (d.durationMs ?? d.DurationMs) || 0;
    stampMs = Date.now();
    const key = (d.title || '') + '|' + (d.artist || '');
    if (key !== coverKey) {
        coverKey = key;
        const img = $('coverImg');
        img.onload = () => $('artBox').classList.add('has-art');
        img.onerror = () => $('artBox').classList.remove('has-art');
        img.src = '/api/cover?k=' + Date.now();
    }
    if (key !== lyrKey) { lyrKey = key; loadLyrics(); }
    isLiked = d.isLiked === true ? true : d.isLiked === false ? false : null;
    const lb = $('likeBtn');
    lb.style.display = isLiked === null ? 'none' : 'flex';
    lb.classList.toggle('liked', isLiked === true);
    paintProg();
}
function paintProg() {
    const p = curPos();
    $('durTime').innerText = fmt(durMs);
    $('posTime').innerText = fmt(Math.min(p, durMs || p));
    $('progFill').style.width = (durMs > 0 ? Math.max(0, Math.min(1, p / durMs)) * 100 : 0) + '%';
    if (lyrLines.length) {
        let idx = 0;
        for (let i = 0; i < lyrLines.length; i++) {
            const t = Number(lyrLines[i].timeMs ?? lyrLines[i].TimeMs) || 0;
            if (p >= t) idx = i; else break;
        }
        if (idx !== lyrIdx) {
            const ch = $('lyrBox').children;
            if (lyrIdx >= 0 && ch[lyrIdx]) ch[lyrIdx].classList.remove('cur');
            const jump = Math.abs(idx - lyrIdx) > 3;
            lyrIdx = idx;
            if (ch[idx]) {
                ch[idx].classList.add('cur');
                if (isPlaying && lyrFollow) followLine(ch[idx], jump);
            }
        }
        updateJumpBtn();
        // Watchdog: the highlight must never silently vanish (desynced DOM,
        // throttled tab, missed tick) — restore it instead of staying dark.
        if (lyrIdx >= 0 && !$('lyrBox').querySelector('.cur')) {
            const chd = $('lyrBox').children;
            if (chd[lyrIdx]) chd[lyrIdx].classList.add('cur');
        }
    }
}
async function control(action) {
    try {
        const res = await fetch('/api/' + action, { method: 'POST', headers: H });
        if (res.ok) applyData(await res.json());
    } catch (e) { /* offline */ }
}
async function toggleLike() {
    try {
        const res = await fetch('/api/like', { method: 'POST', headers: H });
        if (res.ok) { const d = await res.json(); applyData(d.track || d); }
    } catch (e) { /* offline */ }
}
$('progBar').addEventListener('click', async e => {
    if (!durMs || durMs <= 0) return;
    const r = $('progBar').getBoundingClientRect();
    const target = Math.floor(durMs * Math.max(0, Math.min(1, (e.clientX - r.left) / r.width)));
    try {
        const res = await fetch('/api/seek-position?positionMs=' + target + '&durationMs=' + durMs, { method: 'POST', headers: H });
        if (res.ok) { const d = await res.json(); if (d.track) applyData(d.track); }
    } catch (err) { /* offline */ }
});
let volTimer = 0;
$('volSlider').addEventListener('input', e => {
    $('volLevel').innerText = e.target.value;
    clearTimeout(volTimer);
    volTimer = setTimeout(async () => {
        try { await fetch('/api/volume?level=' + e.target.value, { method: 'POST', headers: H }); } catch (err) { /* offline */ }
    }, 300);
});
document.addEventListener('keydown', e => {
    if (e.target && (e.target.tagName === 'INPUT' || e.target.tagName === 'TEXTAREA')) return;
    if (e.code === 'Space') { e.preventDefault(); control('play-pause'); }
    else if (e.code === 'ArrowRight') control('fast-forward');
    else if (e.code === 'ArrowLeft') control('rewind');
    else if (e.code === 'ArrowUp') { e.preventDefault(); control('vol-up'); }
    else if (e.code === 'ArrowDown') { e.preventDefault(); control('vol-down'); }
    else if (e.code === 'KeyN') control('next');
    else if (e.code === 'KeyP') control('prev');
});
setInterval(updateTrack, 2000);
setInterval(paintProg, 250);
updateTrack();
</script>
</body>
</html>
""";

        private static void AttachParentConsole()
        {
            try
            {
                _ = AttachConsole(AttachParentProcess);
            }
            catch
            {
            }
        }

        private const int AttachParentProcess = -1;

        [DllImport("kernel32.dll")]
        private static extern bool AttachConsole(int processId);
    }
}
