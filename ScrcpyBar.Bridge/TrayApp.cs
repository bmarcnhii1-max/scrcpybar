using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using System.Windows.Forms;
using Microsoft.AspNetCore.Builder;
using Microsoft.Win32;

namespace ScrcpyBar.Bridge;

/// <summary>
/// Tray icon for the windowless bridge mode: status, web dashboard shortcut,
/// Windows autostart toggle and exit. Created on the WinForms message-loop thread.
/// </summary>
public sealed class TrayApp : ApplicationContext
{
    private const string DashboardUrl = "http://127.0.0.1:39281";
    private const string AutoRunName = "ScrcpyBar";
    private const string RunKeyPath = @"Software\Microsoft\Windows\CurrentVersion\Run";

    private readonly WebApplication _app;
    private readonly Task _hostStart;
    private readonly NotifyIcon _tray;
    private readonly System.Windows.Forms.Timer _ping;
    private int _trayReasserts;
    private readonly HttpClient _http = new() { Timeout = TimeSpan.FromSeconds(3) };

    public TrayApp(WebApplication app, Task hostStart)
    {
        _app = app;
        _hostStart = hostStart;

        _tray = new NotifyIcon
        {
            Icon = BuildIcon(),
            Text = "ScrcpyBar",
            Visible = true
        };

        var statusItem = new ToolStripMenuItem("Запуск…") { Enabled = false };
        var openItem = new ToolStripMenuItem("Открыть пульт");
        var setupItem = new ToolStripMenuItem("Первоначальная настройка…");
        var autoRunItem = new ToolStripMenuItem("Запускать при входе в Windows") { Checked = IsAutoRunOn() };
        DiscordRpcService? discord = null;
        try
        {
            discord = (DiscordRpcService?)_app.Services.GetService(typeof(DiscordRpcService));
        }
        catch
        {
        }

        var discordItem = new ToolStripMenuItem("Discord Rich Presence")
        {
            Checked = discord?.Enabled ?? false,
            Enabled = discord?.Configured ?? false
        };
        var exitItem = new ToolStripMenuItem("Выход");

        openItem.Click += (_, _) => OpenDashboard();
        _tray.DoubleClick += (_, _) => OpenDashboard();
        setupItem.Click += (_, _) => ShowSetup();
        autoRunItem.Click += (_, _) =>
        {
            var on = !autoRunItem.Checked;
            SetAutoRun(on);
            autoRunItem.Checked = on;
        };
        discordItem.Click += (_, _) =>
        {
            if (discord == null || !discord.Configured)
            {
                return;
            }

            // Toggle from the service state, not the checkbox: POST /api/discord changes
            // Enabled without touching this menu item, so the stale checkmark made the
            // first tray click a silent no-op.
            discord.SetEnabled(!discord.Enabled);
            discordItem.Checked = discord.Enabled;
        };
        // Re-sync before showing: the dashboard/API can toggle Discord without us.
        discordItem.DropDownOpening += (_, _) =>
        {
            if (discord != null)
            {
                discordItem.Checked = discord.Enabled;
                discordItem.Enabled = discord.Configured;
            }
        };
        exitItem.Click += (_, _) =>
        {
            _tray.Visible = false;
            Application.Exit();
        };

        var menu = new ContextMenuStrip();
        menu.Items.Add(statusItem);
        menu.Items.Add(new ToolStripSeparator());
        menu.Items.Add(openItem);
        menu.Items.Add(setupItem);
        menu.Items.Add(autoRunItem);
        menu.Items.Add(discordItem);
        menu.Items.Add(new ToolStripSeparator());
        menu.Items.Add(exitItem);
        _tray.ContextMenuStrip = menu;

        _hostStart.ContinueWith(t =>
        {
            if (t.IsFaulted)
            {
                statusItem.Text = "Ошибка запуска";
                _tray.ShowBalloonTip(
                    6000,
                    "ScrcpyBar",
                    "Bridge не запустился: " + (t.Exception?.GetBaseException().Message ?? "неизвестная ошибка"),
                    ToolTipIcon.Error);
                return;
            }

            statusItem.Text = "Работает — " + DashboardUrl;
            _tray.Visible = true;
            _tray.Text = "ScrcpyBar — работает";
            _tray.ShowBalloonTip(
                4000,
                "ScrcpyBar",
                "Bridge работает. Двойной клик по значку открывает пульт.",
                ToolTipIcon.Info);
        }, TaskScheduler.FromCurrentSynchronizationContext());

        _ping = new System.Windows.Forms.Timer { Interval = 4000 };
        _ping.Tick += async (_, _) =>
        {
            try
            {
                if (_trayReasserts < 4)
                {
                    _trayReasserts++;
                    // At logon the shell/tray may not be ready when the icon registers and
                    // Shell_NotifyIcon then drops it silently (autostart "no tray icon").
                    // Re-register a few times during the first seconds of life.
                    _tray.Visible = false;
                    _tray.Visible = true;
                }
                using var response = await _http.GetAsync(DashboardUrl + "/api/track");
                statusItem.Text = response.IsSuccessStatusCode
                    ? "Работает — " + DashboardUrl
                    : "Офлайн — " + DashboardUrl;
                _tray.Text = response.IsSuccessStatusCode ? "ScrcpyBar — работает" : "ScrcpyBar — офлайн";
            }
            catch
            {
                statusItem.Text = "Офлайн — " + DashboardUrl;
                _tray.Text = "ScrcpyBar — офлайн";
            }
        };
        _ping.Start();

        // First run (or the widget is gone): offer the one-window setup. Never let a
        // setup problem kill the tray loop before Application.Run starts pumping.
        try
        {
            if (!SetupResources.IsSetupDone() && !SetupResources.IsWidgetInstalled())
            {
                ShowSetup();
            }
        }
        catch
        {
        }
    }

    private void ShowSetup()
    {
        foreach (Form form in Application.OpenForms)
        {
            if (form is SetupForm)
            {
                form.Activate();
                return;
            }
        }

        new SetupForm(_app.Services).Show();
    }

    private static void OpenDashboard()
    {
        try
        {
            System.Diagnostics.Process.Start(
                new System.Diagnostics.ProcessStartInfo(DashboardUrl) { UseShellExecute = true });
        }
        catch
        {
        }
    }

    protected override void ExitThreadCore()
    {
        // Do not block the WinForms UI thread waiting for the host: that deadlocks
        // shutdown until the timeout expires. Fire the stop off-thread instead.
        try
        {
            _ping.Stop();
            _ping.Dispose();
            _tray.Visible = false;
            _tray.Dispose();
            _http.Dispose();
            _ = Task.Run(async () =>
            {
                try
                {
                    var stop = _app.StopAsync();
                    var done = await Task.WhenAny(stop, Task.Delay(TimeSpan.FromSeconds(5)));
                    if (done != stop)
                    {
                        // Host is stuck; the process exit will tear it down.
                        return;
                    }
                    await stop;
                }
                catch
                {
                }
            });
        }
        catch
        {
        }

        base.ExitThreadCore();
    }

    private static bool IsAutoRunOn()
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(RunKeyPath);
            return key?.GetValue(AutoRunName) != null;
        }
        catch
        {
            return false;
        }
    }

    private static void SetAutoRun(bool on)
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(RunKeyPath, writable: true);
            if (key == null)
            {
                return;
            }

            if (on)
            {
                key.SetValue(AutoRunName, "\"" + Application.ExecutablePath + "\"");
            }
            else
            {
                key.DeleteValue(AutoRunName, throwOnMissingValue: false);
            }
        }
        catch
        {
        }
    }

    private static Icon BuildIcon()
    {
        using var bmp = new Bitmap(32, 32);
        using var g = Graphics.FromImage(bmp);
        g.SmoothingMode = SmoothingMode.AntiAlias;
        using var bg = new SolidBrush(Color.FromArgb(255, 11, 15, 25));
        using var fg = new SolidBrush(Color.FromArgb(255, 48, 209, 88));
        g.FillEllipse(bg, 1, 1, 30, 30);
        using var font = new Font("Segoe UI Symbol", 17f, FontStyle.Bold, GraphicsUnit.Pixel);
        using var format = new StringFormat
        {
            Alignment = StringAlignment.Center,
            LineAlignment = StringAlignment.Center
        };
        g.DrawString("♪", font, fg, new RectangleF(0, 0, 32, 32), format);
        // GetHicon() returns an unmanaged handle that must be destroyed.
        // Clone the icon so we own a managed copy and destroy the handle.
        IntPtr handle = bmp.GetHicon();
        try
        {
            return (Icon)Icon.FromHandle(handle).Clone();
        }
        finally
        {
            DestroyIcon(handle);
        }
    }

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool DestroyIcon(IntPtr handle);
}
