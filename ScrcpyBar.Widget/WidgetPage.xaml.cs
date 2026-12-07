using System;
using System.Collections.Generic;
using System.IO;
using System.Net.Http;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using Windows.Data.Json;
using Windows.Foundation;
using Windows.Storage;
using Windows.UI;

using Windows.UI.Xaml;
using Windows.UI.Xaml.Controls;
using Windows.UI.Xaml.Input;
using Windows.UI.Xaml.Media;
using Windows.UI.Xaml.Media.Animation;
using Windows.UI.Xaml.Navigation;
using Microsoft.Gaming.XboxGameBar;

namespace ScrcpyBar.Widget
{
    public sealed partial class WidgetPage : Page
    {
        private XboxGameBarWidget _widget;
        private readonly HttpClient _http = new HttpClient { Timeout = TimeSpan.FromSeconds(2) };
        private readonly DispatcherTimer _timer = new DispatcherTimer();
        // Configurable bridge address (LocalSettings "BridgeBaseUrl"), localhost default.
        private static string BaseApi
        {
            get
            {
                try
                {
                    var v = ApplicationData.Current.LocalSettings.Values["BridgeBaseUrl"]?.ToString();
                    if (!string.IsNullOrWhiteSpace(v) && (v.StartsWith("http://127.0.0.1", StringComparison.Ordinal) || v.StartsWith("http://localhost", StringComparison.Ordinal)))
                    {
                        return v.TrimEnd('/');
                    }
                }
                catch { }
                return "http://127.0.0.1:39281";
            }
        }
        private CancellationTokenSource _cts = new CancellationTokenSource();
        private bool _fetchInFlight;
        private bool _fetchPending;
        private bool _subscribed;
        private readonly Dictionary<FrameworkElement, Storyboard> _animations = new Dictionary<FrameworkElement, Storyboard>();
        // Segoe MDL2 Assets private-use codepoints for the transport glyphs.
        private static readonly string GlyphPlay = ((char)0xE768).ToString();
        private static readonly string GlyphPause = ((char)0xE769).ToString();
        private bool _isPlaying = false;
    private bool? _isLiked;
        private bool _isSeeking;
        private double _durationSeconds;
        private double _positionSeconds;
        private double _seekSeconds;
        private string _coverKey = "";
        private bool _coverLoaded;
        private DateTime _coverAttemptedAt = DateTime.MinValue;
        private int _coverAttempts;

        // --- karaoke lyrics -------------------------------------------------
        // The sweep is driven by CompositionTarget.Rendering (vsync) instead of a
        // DispatcherTimer: the Game Bar host throttles UI timers, which made the
        // fill crawl at a few fps. Rendering ticks at display rate while open.
        private readonly List<LyricLine> _lyrics = new List<LyricLine>();
        private bool _lyricsEnabled;
        private bool _lyricsLoading;
        private bool _lyricsFetchPending;
        private string _lyricsKey = "";
        private string _karaokeText = "";
        private int _lastLyricIndex = -2;
        private double _positionMs;
        private DateTime _positionStampUtc = DateTime.UtcNow;
        private string _currentTitle = "";
        private string _currentArtist = "";
        private string _lastLoggedTrack = "";
        private DateTime _lyricsLastAttemptUtc = DateTime.MinValue;
        private bool _lyricsUnavailable;

        // --- click a line to jump there ----------------------------------------
        // A cold lyrics lookup can take a few seconds while the bridge reaches lrclib.net.
        private readonly HttpClient _lyricsHttp = new HttpClient { Timeout = TimeSpan.FromSeconds(20) };
        private readonly HttpClient _seekHttp = new HttpClient { Timeout = TimeSpan.FromSeconds(10) };
        private int _prevIndex = -1;
        private int _curIndex = -1;
        private int _nextIndex = -1;

        private sealed class LyricWord
        {
            public long TimeMs;
            public long EndMs;
            public string Text = "";
        }

        private sealed class LyricLine
        {
            public long TimeMs;
            public string Text = "";
            public List<LyricWord> Words = new List<LyricWord>();
        }

        public WidgetPage()
        {
            this.InitializeComponent();
            ApplyLanguage();

            _timer.Interval = TimeSpan.FromSeconds(1);
            _timer.Tick += async (s, e) =>
            {
                if (_fetchInFlight)
                {
                    return;
                }
                await FetchTrackAsync();
            };
        }

        private void OnCompositionRendering(object sender, object e)
        {
            UpdateKaraoke();
            UpdateProgressSmooth();
        }

        /// <summary>
        /// Advances the progress bar and thumb on every frame so motion stays
        /// smooth between the 1-second track polls. Reads only, never touches
        /// the cached position state (the next poll re-anchors it).
        /// </summary>
        private void UpdateProgressSmooth()
        {
            if (_durationSeconds <= 0 || _isSeeking || !_isPlaying)
            {
                return;
            }

            double elapsed = (DateTime.UtcNow - _positionStampUtc).TotalSeconds;
            double shown = Math.Max(0, Math.Min(_durationSeconds, _positionMs / 1000.0 + elapsed));
            if (Math.Abs(shown - _positionSeconds) < 0.05)
            {
                return;
            }

            _positionSeconds = shown;
            if (TrackProgress != null)
            {
                TrackProgress.Value = shown;
            }
            if (PositionText != null)
            {
                PositionText.Text = FormatTime(shown);
            }
            UpdateSeekThumb();
        }

        protected override void OnNavigatedTo(NavigationEventArgs e)
        {
            if (e.Parameter is XboxGameBarWidgetActivatedEventArgs widgetArgs)
            {
                _widget = new XboxGameBarWidget(widgetArgs, Window.Current.CoreWindow, Frame);
            }

            _cts?.Cancel();
            _cts?.Dispose();
            _cts = new CancellationTokenSource();
            _timer.Start();
            if (!_subscribed)
            {
                CompositionTarget.Rendering += OnCompositionRendering;
                _subscribed = true;
            }

            _ = FetchTrackAsync();
            // The bridge may have resolved the lyrics since the last attempt (restart, backoff
            // expired), so opening the panel re-asks instead of sticking to the old failure.
            if (_lyricsEnabled && _lyricsUnavailable)
            {
                _ = FetchLyricsAsync();
            }
        }

        protected override void OnNavigatedFrom(NavigationEventArgs e)
        {
            _timer.Stop();
            if (_subscribed)
            {
                CompositionTarget.Rendering -= OnCompositionRendering;
                _subscribed = false;
            }

            _cts?.Cancel();
            _http.Dispose();
            _lyricsHttp.Dispose();
            _seekHttp.Dispose();
            foreach (var storyboard in _animations.Values)
            {
                storyboard.Stop();
            }
            _animations.Clear();
        }

        // --- safe JSON access -------------------------------------------------
        // GetNamedBoolean/String/Number throw on type mismatch; a bridge that sends
        // null where a number is expected must not look like "Мост офлайн".
        private static bool JBool(JsonObject json, string name, bool fallback = false)
            => json.TryGetValue(name, out var v) && v.ValueType == JsonValueType.Boolean ? v.GetBoolean() : fallback;

        private static string JString(JsonObject json, string name, string fallback = "")
            => json.TryGetValue(name, out var v) && v.ValueType == JsonValueType.String ? v.GetString() : fallback;

        private static double JNumber(JsonObject json, string name, double fallback = 0)
            => json.TryGetValue(name, out var v) && v.ValueType == JsonValueType.Number ? v.GetNumber() : fallback;

        private async Task FetchTrackAsync()
        {
            if (_fetchInFlight)
            {
                // Queue instead of dropping: after a seek the UI expects this refresh
                // to re-anchor, and a poll in flight must not silently eat it.
                _fetchPending = true;
                return;
            }

            _fetchInFlight = true;
            // Snapshot the token: filters must test the token this request used,
            // not whatever _cts field happens to hold when the exception lands.
            var token = _cts.Token;
            try
            {
                string payload = await GetUtf8StringAsync(_http, $"{BaseApi}/api/track", token);
                if (JsonObject.TryParse(payload, out JsonObject json))
                {
                    ApplyTrackData(json);
                }

                // The bridge might have been busy when the lyrics were first requested, so the
                // same song is re-tried every 30s while the panel is open.
                if (_lyricsEnabled && _lyricsUnavailable && !_lyricsLoading &&
                    (DateTime.UtcNow - _lyricsLastAttemptUtc).TotalSeconds > 30)
                {
                    _ = FetchLyricsAsync();
                }
            }
            catch (TaskCanceledException) when (token.IsCancellationRequested)
            {
            }
            catch
            {
                if (token.IsCancellationRequested)
                {
                    return;
                }

                if (StatusDot != null) StatusDot.Fill = new SolidColorBrush(Color.FromArgb(255, 239, 68, 68)); // Red
                if (StatusText != null) StatusText.Text = L("Мост офлайн", "Bridge offline", "Міст офлайн");
                if (TrackTitleText != null) TrackTitleText.Text = L("Служба не запущена", "Service not running", "Службу не запущено");
                if (TrackArtistText != null) TrackArtistText.Text = L("Запусти ScrcpyBar.Bridge", "Start ScrcpyBar.Bridge", "Запусти ScrcpyBar.Bridge");
                if (TrackAppText != null) TrackAppText.Text = "--";
                ClearCover();
                if (MusicIcon != null) MusicIcon.Foreground = new SolidColorBrush(Color.FromArgb(255, 107, 114, 128));
            }
            finally
            {
                _fetchInFlight = false;
                if (_fetchPending)
                {
                    _fetchPending = false;
                    _ = FetchTrackAsync();
                }
            }
        }

        /// <summary>
        /// Reads a response as raw bytes and decodes them as UTF-8.
        ///
        /// The bridge already sends `Content-Type: application/json; charset=utf-8` and UTF-8
        /// bytes, but the UWP HttpClient does not reliably honour the charset parameter, so
        /// `GetStringAsync` turned every Cyrillic track title into mojibake. Decoding the bytes
        /// explicitly removes the only step that could re-encode the payload.
        /// </summary>
        private static async Task<string> GetUtf8StringAsync(HttpClient client, string url, CancellationToken ct = default)
        {
            using (var response = await client.GetAsync(new Uri(url), ct))
            {
                if (!response.IsSuccessStatusCode)
                {
                    throw new InvalidOperationException("HTTP " + (int)response.StatusCode);
                }

                return await GetUtf8StringAsync(response, ct);
            }
        }

        private static async Task<string> GetUtf8StringAsync(HttpResponseMessage response, CancellationToken ct = default)
        {
            const int limit = 5 * 1024 * 1024;
            if (response.Content.Headers.ContentLength > limit)
            {
                throw new InvalidOperationException("Response too large");
            }

            // Stream with a hard cap: the previous check ran after the whole body
            // was already buffered in memory.
            using (var stream = await response.Content.ReadAsStreamAsync())
            using (var ms = new MemoryStream())
            {
                var buffer = new byte[16 * 1024];
                int read;
                while ((read = await stream.ReadAsync(buffer, 0, buffer.Length, ct)) > 0)
                {
                    if (ms.Length + read > limit)
                    {
                        throw new InvalidOperationException("Response too large");
                    }
                    ms.Write(buffer, 0, read);
                }
                return new UTF8Encoding(false).GetString(ms.ToArray());
            }
        }

        /// <summary>
        /// YouTube sometimes reports the video title as the artist (channel name
        /// instead of a performer). Showing it twice is noise, so it is hidden.
        /// </summary>
        private static bool IsDuplicateArtist(string title, string artist)
        {
            string normalized = NormalizeName(artist);
            return normalized.Length > 0 && normalized == NormalizeName(title);
        }

        private static string NormalizeName(string value)
        {
            var builder = new StringBuilder(value.Length);
            foreach (char c in value.ToLowerInvariant().Replace('ё', 'е'))
            {
                if (char.IsLetterOrDigit(c))
                {
                    builder.Append(c);
                }
            }
            return builder.ToString();
        }

        private void ApplyTrackData(JsonObject json)
        {
            bool connected = JBool(json, "connected", false);
            bool hasTrack = JBool(json, "hasTrack", false);
            string title = JString(json, "title", "");
            string artist = JString(json, "artist", "");
            string appName = JString(json, "appName", "");
            _isPlaying = JBool(json, "isPlaying", false);
            double volume = JNumber(json, "volumeCurrent", 0);

            if (!connected)
            {
                StatusDot.Fill = new SolidColorBrush(Color.FromArgb(255, 239, 68, 68));
                StatusText.Text = L("Нет телефона", "No phone", "Немає телефону");
                TrackTitleText.Text = L("Телефон не подключен", "Phone not connected", "Телефон не підключено");
                TrackArtistText.Text = L("Включи отладку по USB", "Enable USB debugging", "Увімкни налагодження USB");
                TrackAppText.Text = "--";
                ClearCover();
                MusicIcon.Foreground = new SolidColorBrush(Color.FromArgb(255, 107, 114, 128));
                PlayIcon.Glyph = GlyphPlay;
                LikeButton.Visibility = Visibility.Collapsed;
                // Reset progress: keeping the old duration left the seek bar live
                // against a track that no longer exists.
                _durationSeconds = 0;
                _positionSeconds = 0;
                _positionMs = 0;
                _isSeeking = false;
                _isLiked = null;
                ProgressPanel.Visibility = Visibility.Collapsed;
                if (PositionText != null) PositionText.Text = FormatTime(0);
                if (DurationText != null) DurationText.Text = FormatTime(0);
                UpdateSeekThumb();
                return;
            }

            StatusDot.Fill = new SolidColorBrush(Color.FromArgb(255, 16, 185, 129)); // Green
            StatusText.Text = L("Онлайн", "Online", "Онлайн");

                TrackTitleText.Text = string.IsNullOrWhiteSpace(title) ? L("Нет трека", "No track", "Немає трека") : title;
                TrackArtistText.Text = string.IsNullOrWhiteSpace(artist) ? (hasTrack ? "" : L("Запусти музыку на телефоне", "Play music on your phone", "Запусти музику на телефоні"))
                    : IsDuplicateArtist(title, artist) ? "" : artist;
                TrackAppText.Text = appName;

                bool? isLiked = null;
                if (json.TryGetValue("isLiked", out var likedValue) && likedValue.ValueType == JsonValueType.Boolean)
                {
                    isLiked = likedValue.GetBoolean();
                }
                _isLiked = isLiked;
                UpdateLikeButton();

            // Log the decoded text so an encoding problem shows up in widget.log instead of
            // having to be guessed from a screenshot.
            string logKey = $"{title}|{artist}|{appName}";
            if (logKey != _lastLoggedTrack)
            {
                _lastLoggedTrack = logKey;
                SeekLog.Write($"track title='{title}' artist='{artist}' app='{appName}'");
            }

            VolText.Text = volume.ToString("0");
            UpdateProgress(json);
            _ = RefreshCoverAsync(json);
            _currentTitle = title;
            _currentArtist = artist;
            TrackLyricsKey(hasTrack, title, artist);

            if (_isPlaying)
            {
                PlayIcon.Glyph = GlyphPause;
                MusicIcon.Foreground = new SolidColorBrush(Color.FromArgb(255, 16, 124, 65)); // Xbox green
            }
            else
            {
                PlayIcon.Glyph = GlyphPlay;
                MusicIcon.Foreground = new SolidColorBrush(Color.FromArgb(255, 156, 163, 175));
            }
        }

        private void ClearCover()
        {
            _coverKey = "";
            _coverAttempts = 0;
            _coverLoaded = false;
            CoverImage.Source = null;
            CoverImage.Visibility = Visibility.Collapsed;
            MusicIcon.Visibility = Visibility.Visible;
        }

        private async Task RefreshCoverAsync(JsonObject json)
        {
            if (!JBool(json, "hasTrack", false))
            {
                ClearCover();
                return;
            }

            string albumArtPath = JString(json, "albumArtPath", "");
            string key = string.IsNullOrWhiteSpace(albumArtPath)
                ? ""
                : $"{albumArtPath}|{JString(json, "title", "")}|{JString(json, "artist", "")}";

            if (_coverLoaded && key.Length > 0 && key == _coverKey)
            {
                return;
            }

            // Retry the same track at a slow cadence so a cover that shows up late still appears.
            if (key == _coverKey && (DateTime.UtcNow - _coverAttemptedAt).TotalSeconds < 5)
            {
                return;
            }

            if (key != _coverKey)
            {
                _coverAttempts = 0;
            }
            if (_coverAttempts >= 5)
            {
                // Give up on this cover instead of re-requesting it every 5s forever.
                return;
            }
            _coverAttempts++;

            _coverKey = key;
            _coverAttemptedAt = DateTime.UtcNow;
            _coverLoaded = false;
            CoverImage.Visibility = Visibility.Collapsed;
            MusicIcon.Visibility = Visibility.Visible;

            try
            {
                // _seekHttp (10s): covers routinely outgrow the 2s polling timeout.
                using (var response = await _seekHttp.GetAsync(new Uri($"{BaseApi}/api/cover?t={DateTimeOffset.UtcNow.ToUnixTimeSeconds()}"), _cts.Token))
                {
                    if (!response.IsSuccessStatusCode)
                    {
                        SeekLog.Write($"cover fetch failed: HTTP {(int)response.StatusCode}");
                        return;
                    }

                    if (response.Content.Headers.ContentLength > 10 * 1024 * 1024)
                    {
                        SeekLog.Write("cover fetch failed: response too large");
                        return;
                    }

                    byte[] bytes;
                    using (var stream = await response.Content.ReadAsStreamAsync())
                    using (var ms = new MemoryStream())
                    {
                        var buffer = new byte[16 * 1024];
                        int read;
                        while ((read = await stream.ReadAsync(buffer, 0, buffer.Length, _cts.Token)) > 0)
                        {
                            if (ms.Length + read > 10 * 1024 * 1024)
                            {
                                return;
                            }
                            ms.Write(buffer, 0, read);
                        }
                        bytes = ms.ToArray();
                    }
                    if (bytes.Length == 0 || _coverKey != key)
                    {
                        return;
                    }

                var bitmap = new Windows.UI.Xaml.Media.Imaging.BitmapImage();
                using (var stream = new Windows.Storage.Streams.InMemoryRandomAccessStream())
                using (var writer = new Windows.Storage.Streams.DataWriter(stream))
                {
                    writer.WriteBytes(bytes);
                    await writer.StoreAsync();
                    writer.DetachStream();
                    stream.Seek(0);
                    await bitmap.SetSourceAsync(stream);
                }

                if (_coverKey != key)
                {
                    return;
                }

                CoverImage.Source = bitmap;
                CoverImage.Visibility = Visibility.Visible;
                MusicIcon.Visibility = Visibility.Collapsed;
                _coverLoaded = true;
                FadeIn(CoverImage, 0, 1, 320);
                }
            }
            catch (Exception ex)
            {
                SeekLog.Write($"cover fetch failed: {ex.Message}");
            }
        }

        // ---------------------------------------------------------------- karaoke lyrics

        // Interface language: "ru" (default), "en" or "uk". The header button cycles
        // it; lyrics translation follows the same language.
        private string _uiLang = "ru";

        private void LyricsLang_Click(object sender, RoutedEventArgs e)
        {
            _uiLang = _uiLang == "ru" ? "en" : _uiLang == "en" ? "uk" : "ru";
            UpdateLyricsLangButton();
            ApplyLanguage();
            _ = FetchTrackAsync();

            if (!_lyricsEnabled)
            {
                return;
            }

            // Same track, different language: drop the lines so the fetch below
            // cannot be mistaken for a duplicate request.
            _lyricsKey = "";
            TrackLyricsKey(!string.IsNullOrWhiteSpace(_currentTitle), _currentTitle, _currentArtist);
            UpdateKaraoke();
        }

        private void UpdateLyricsLangButton()
        {
            LyricsLangBtn.Content = _uiLang == "en" ? "EN" : _uiLang == "uk" ? "UA" : "RU";
            LyricsLangBtn.Background = new SolidColorBrush(Color.FromArgb(255, 16, 124, 65));
            LyricsLangBtn.Foreground = new SolidColorBrush(Color.FromArgb(255, 255, 255, 255));
        }

        /// <summary>Pick a UI string by interface language (argument order: ru, en, uk).</summary>
        private string L(string ru, string en, string uk)
            => _uiLang == "en" ? en : _uiLang == "uk" ? uk : ru;

        /// <summary>Repaints all static chrome strings in the current interface language.</summary>
        private void ApplyLanguage()
        {
            LyricsToggleBtn.Content = L("Текст", "Lyrics", "Текст");
            ToolTipService.SetToolTip(LyricsToggleBtn, L("Слова песни", "Song lyrics", "Слова пісні"));
            ToolTipService.SetToolTip(LyricsLangBtn, L("Язык интерфейса и перевода", "Interface & translation language", "Мова інтерфейсу та перекладу"));
            ToolTipService.SetToolTip(PrevButton, L("Предыдущий трек", "Previous track", "Попередній трек"));
            ToolTipService.SetToolTip(NextButton, L("Следующий трек", "Next track", "Наступний трек"));
            ToolTipService.SetToolTip(PlayButton, L("Пауза / Воспроизведение", "Pause / Play", "Пауза / Відтворення"));
            ToolTipService.SetToolTip(LikeButton, L("Нравится", "Like", "Подобається"));
            ToolTipService.SetToolTip(RefreshButton, L("Обновить вручную", "Refresh manually", "Оновити вручну"));
            string lineTip = L("Нажми — перейти к этой строке", "Click to jump to this line", "Натисни — перейти до цього рядка");
            ToolTipService.SetToolTip(LyricPrev, lineTip);
            ToolTipService.SetToolTip(LyricCurHost, lineTip);
            ToolTipService.SetToolTip(LyricNext, lineTip);
            if (string.IsNullOrEmpty(_lyricsKey))
            {
                LyricsStatus.Text = L("Слова песни", "Song lyrics", "Слова пісні");
            }
        }

        private void LyricsToggle_Click(object sender, RoutedEventArgs e)
        {
            SetLyricsEnabled(!_lyricsEnabled);
        }

        private void SetLyricsEnabled(bool enabled)
        {
            _lyricsEnabled = enabled;
            LyricsToggleBtn.Background = _lyricsEnabled
                ? new SolidColorBrush(Color.FromArgb(255, 16, 124, 65))
                : new SolidColorBrush(Color.FromArgb(21, 255, 255, 255));
            LyricsToggleBtn.Foreground = _lyricsEnabled
                ? new SolidColorBrush(Color.FromArgb(255, 255, 255, 255))
                : new SolidColorBrush(Color.FromArgb(255, 156, 163, 175));

            TrackInfoPanel.Visibility = _lyricsEnabled ? Visibility.Collapsed : Visibility.Visible;
            LyricsPanel.Visibility = _lyricsEnabled ? Visibility.Visible : Visibility.Collapsed;
            FadeIn(_lyricsEnabled ? LyricsPanel : TrackInfoPanel, 0, 1, 240);

            if (_lyricsEnabled)
            {
                TrackLyricsKey(!string.IsNullOrWhiteSpace(_currentTitle), _currentTitle, _currentArtist);
                UpdateKaraoke();
            }
        }

        /// <summary>Persists the panel state across suspend/termination.</summary>
        internal void PersistLyrics()
        {
            try
            {
                var values = ApplicationData.Current.LocalSettings.Values;
                values["LyricsEnabled"] = _lyricsEnabled;
                values["UiLang"] = _uiLang;
                values["LyricsLang"] = _uiLang;
            }
            catch { }
        }

        /// <summary>Restores the persisted panel state.</summary>
        internal void RestoreLyrics()
        {
            try
            {
                var values = ApplicationData.Current.LocalSettings.Values;
                var savedLang = values.TryGetValue("UiLang", out var lv) ? lv as string : null;
                if (savedLang != "ru" && savedLang != "en" && savedLang != "uk")
                {
                    savedLang = values.TryGetValue("LyricsLang", out var lv2) ? lv2 as string : null;
                }
                if (savedLang == "ru" || savedLang == "en" || savedLang == "uk")
                {
                    _uiLang = savedLang;
                }
                else if (values.TryGetValue("LyricsRu", out var ru) && ru is bool && (bool)ru)
                {
                    _uiLang = "ru";
                }

                if (values.TryGetValue("LyricsEnabled", out var en) && en is bool && (bool)en)
                {
                    SetLyricsEnabled(true);
                }
                else if (values.TryGetValue("LyricsEnabled", out var en2) && en2 is bool && !(bool)en2)
                {
                    SetLyricsEnabled(false);
                }

                UpdateLyricsLangButton();
                ApplyLanguage();
            }
            catch { }
        }

        /// <summary>Fetches lyrics again whenever the song changes while the panel is open.</summary>
        private void TrackLyricsKey(bool hasTrack, string title, string artist)
        {
            if (!_lyricsEnabled)
            {
                return;
            }

            string key = hasTrack ? $"{title}|{artist}" : "";
            if (key == _lyricsKey)
            {
                return;
            }

            _lyricsKey = key;
            _lyrics.Clear();
            _karaokeText = "";
            _prevIndex = -1;
            _curIndex = -1;
            _nextIndex = -1;
            _lastLyricIndex = -2;
            SetCurrentLine("");
            LyricPrev.Text = "";
            LyricNext.Text = "";
            ShowKaraokeLines();

            if (!hasTrack)
            {
                LyricsStatus.Text = L("Нет трека", "No track", "Немає трека");
                return;
            }

            _ = FetchLyricsAsync();
        }

        private async Task FetchLyricsAsync()
        {
            if (_lyricsLoading)
            {
                // A lookup is already running. Remember the request instead of dropping it, or
                // the new track would never get its lyrics.
                _lyricsFetchPending = true;
                return;
            }

            _lyricsLoading = true;
            _lyricsLastAttemptUtc = DateTime.UtcNow;
            string requestedKey = _lyricsKey;
            var token = _cts.Token;
            try
            {
                // Scoped to the exact track the widget shows: right after a track switch the
                // bridge's "now playing" can still be the previous song.
                var query = new System.Text.StringBuilder("?t=").Append(DateTimeOffset.UtcNow.ToUnixTimeSeconds());
                query.Append("&lang=").Append(_uiLang);
                if (requestedKey.Length > 0)
                {
                    query.Append("&title=").Append(Uri.EscapeDataString(_currentTitle));
                    query.Append("&artist=").Append(Uri.EscapeDataString(_currentArtist));
                    if (_durationSeconds > 0)
                    {
                        query.Append("&durationMs=").Append((long)Math.Round(_durationSeconds * 1000));
                    }
                }
                string payload = await GetUtf8StringAsync(_lyricsHttp, $"{BaseApi}/api/lyrics{query}", token);
                if (!JsonObject.TryParse(payload, out JsonObject json))
                {
                    if (requestedKey == _lyricsKey)
                    {
                        LyricsStatus.Text = L("Слова недоступны", "Lyrics unavailable", "Слова недоступні");
                        _lyricsUnavailable = true;
                    }
                    else
                    {
                        _lyricsFetchPending = true;
                    }
                    return;
                }

                bool found = JBool(json, "ok", false);
                bool instrumental = JBool(json, "instrumental", false);
                bool synced = JBool(json, "synced", false);
                string plain = JString(json, "plain", "");
                string version = JString(json, "version", "");
                string source = JString(json, "source", "lrclib");

            if (instrumental)
            {
                if (requestedKey == _lyricsKey)
                {
                    _lyricsUnavailable = false;
                    LyricsStatus.Text = L("Инструментальная композиция", "Instrumental track", "Інструментальна композиція");
                    SetCurrentLine("");
                }
                else
                {
                    _lyricsFetchPending = true;
                }
                return;
            }

            if (!found)
            {
                if (requestedKey == _lyricsKey)
                {
                    _lyricsUnavailable = true;
                    // Same track, genuinely nothing: clear the lines too, or the panel
                    // keeps showing stale lyrics under a "not found" label.
                    LyricsStatus.Text = L("Слова не найдены", "Lyrics not found", "Слова не знайдено");
                    ShowKaraokeLines();
                    _lyrics.Clear();
                    _karaokeText = "";
                    _prevIndex = -1;
                    _curIndex = -1;
                    _nextIndex = -1;
                    _lastLyricIndex = -2;
                    SetCurrentLine("");
                    LyricPrev.Text = "";
                    LyricNext.Text = "";
                }
                else
                {
                    _lyricsFetchPending = true;
                }
                return;
            }


                var parsed = new List<LyricLine>();
                // Structured lines (with per-word timings when the provider has them).
                // linesText stays as a fallback for older bridge builds.
                bool usedStructured = false;
                if (json.TryGetValue("lines", out var linesValue) && linesValue.ValueType == JsonValueType.Array)
                {
                    foreach (var lineValue in linesValue.GetArray())
                    {
                        if (lineValue.ValueType != JsonValueType.Object)
                        {
                            continue;
                        }
                        var lineObj = lineValue.GetObject();
                        var line = new LyricLine
                        {
                            TimeMs = (long)JNumber(lineObj, "timeMs", 0),
                            Text = JString(lineObj, "text", "")
                        };
                        if (lineObj.TryGetValue("words", out var wordsValue) && wordsValue.ValueType == JsonValueType.Array)
                        {
                            foreach (var wordValue in wordsValue.GetArray())
                            {
                                if (wordValue.ValueType != JsonValueType.Object)
                                {
                                    continue;
                                }
                                var wordObj = wordValue.GetObject();
                                string wordText = JString(wordObj, "text", "");
                                if (wordText.Length == 0)
                                {
                                    continue;
                                }
                                line.Words.Add(new LyricWord
                                {
                                    TimeMs = (long)JNumber(wordObj, "t", 0),
                                    EndMs = (long)JNumber(wordObj, "e", 0),
                                    Text = wordText
                                });
                            }
                        }
                        parsed.Add(line);
                    }
                    usedStructured = parsed.Count > 0;
                }
                if (!usedStructured)
                {
                    string linesText = JString(json, "linesText", "");
                    if (!string.IsNullOrWhiteSpace(linesText))
                    {
                        foreach (var rawRaw in linesText.Split('\n'))
                        {
                            string raw = rawRaw.TrimEnd('\r');
                            if (raw.Length == 0)
                            {
                                continue;
                            }

                            int tab = raw.IndexOf('\t');
                            if (tab <= 0)
                            {
                                continue;
                            }

                            if (!long.TryParse(raw.Substring(0, tab), out long timeMs))
                            {
                                continue;
                            }

                            parsed.Add(new LyricLine { TimeMs = timeMs, Text = raw.Substring(tab + 1) });
                        }
                    }
                }

                // Bisssearch assumes ascending times: a malformed payload must not break it.
                parsed.Sort((a, b) => a.TimeMs.CompareTo(b.TimeMs));

                // The track may have changed while the lookup was running. In that case the
                // result belongs to the old song and has to be thrown away.
                if (requestedKey != _lyricsKey)
                {
                    _lyricsFetchPending = true;
                    return;
                }

                _lyricsUnavailable = false;
                _lyrics.Clear();
                _lyrics.AddRange(parsed);

                // When lrclib serves a different cut of the song ("(Clean)", "(Paused)"),
                // the label names it so a masked line is not a mystery.
                string versionSuffix = string.IsNullOrEmpty(version) ? "" : " " + version;
                LyricsStatus.Text = synced
                    ? L("Синхронные слова", "Synced lyrics", "Синхронні слова") + versionSuffix + " · " + source
                    : L("Слова песни", "Song lyrics", "Слова пісні") + versionSuffix + " · " + source;

                if (_lyrics.Count == 0)
                {
                    // No timed lyrics: show the full plain text in its own scrollable
                    // view. The karaoke current-line label caps at 3 lines and would
                    // truncate everything past them with no way to scroll.
                    ShowPlainLyrics(plain);
                }
                else
                {
                    ShowKaraokeLines();
                    UpdateKaraoke();
                }
            }
            catch (TaskCanceledException) when (token.IsCancellationRequested)
            {
            }
            catch
            {
                if (requestedKey == _lyricsKey)
                {
                    LyricsStatus.Text = L("Слова недоступны", "Lyrics unavailable", "Слова недоступні");
                    _lyricsUnavailable = true;
                }
                else
                {
                    _lyricsFetchPending = true;
                }
            }
            finally
            {
                _lyricsLoading = false;
                if (_lyricsFetchPending)
                {
                    _lyricsFetchPending = false;
                    _ = FetchLyricsAsync();
                }
            }
        }

        /// <summary>
        /// Moves the karaoke highlight to the line that is playing right now and fills the part
        /// of it that has already been sung.
        /// </summary>
        private void ShowPlainLyrics(string plain)
        {
            if (KaraokeLines != null) KaraokeLines.Visibility = Visibility.Collapsed;
            if (PlainLyricsText != null) PlainLyricsText.Text = plain;
            if (PlainLyricsViewer != null) PlainLyricsViewer.Visibility = Visibility.Visible;
        }

        private void ShowKaraokeLines()
        {
            if (PlainLyricsViewer != null) PlainLyricsViewer.Visibility = Visibility.Collapsed;
            if (KaraokeLines != null) KaraokeLines.Visibility = Visibility.Visible;
        }

        private void UpdateKaraoke()
        {
            if (!_lyricsEnabled || _lyrics.Count == 0)
            {
                return;
            }

            double position = _positionMs;
            if (_isPlaying)
            {
                position += (DateTime.UtcNow - _positionStampUtc).TotalMilliseconds;
            }

            // Lines are sorted by time, so binary search beats the linear scan
            // that ran on every vsync frame.
            int index = -1;
            int lo = 0;
            int hi = _lyrics.Count - 1;
            while (lo <= hi)
            {
                int mid = lo + ((hi - lo) >> 1);
                if (_lyrics[mid].TimeMs <= position)
                {
                    index = mid;
                    lo = mid + 1;
                }
                else
                {
                    hi = mid - 1;
                }
            }

            if (index < 0)
            {
                // The playhead is still before the first line. Showing it as the current line
                // keeps the panel readable right from the start instead of showing nothing.
                index = 0;
            }

            var current = _lyrics[index];

            SetLyricText(LyricPrev, index > 0 ? _lyrics[index - 1].Text : "");
            SetLyricText(LyricNext, index + 1 < _lyrics.Count ? _lyrics[index + 1].Text : "");
            _prevIndex = index > 0 ? index - 1 : -1;
            _curIndex = index;
            _nextIndex = index + 1 < _lyrics.Count ? index + 1 : -1;

            if (index != _lastLyricIndex)
            {
                _lastLyricIndex = index;
                AnimateLyricChange();
            }

            long lineEndMs = index + 1 < _lyrics.Count
                ? _lyrics[index + 1].TimeMs
                : (long)position + 8000;

            SetCurrentLineWords(current, position, lineEndMs);
        }

        // ---------------------------------------------------------------- animations

        /// <summary>
        /// The karaoke lines change with the song, so the swap itself is the animation: the
        /// current line slides up from below, the neighbours follow with a lighter move.
        /// </summary>
        private void AnimateLyricChange()
        {
            SlideAndFade(LyricCurHost, fromOffset: 16, toOpacity: 1.0);
            SlideAndFade(LyricNext, fromOffset: 10, toOpacity: 0.45);
            SlideAndFade(LyricPrev, fromOffset: 10, toOpacity: 0.6);
        }

        private void SlideAndFade(UIElement element, double fromOffset, double toOpacity)
        {
            if (element == null)
            {
                return;
            }

            var transform = element.RenderTransform as TranslateTransform;
            if (transform == null)
            {
                transform = new TranslateTransform();
                element.RenderTransform = transform;
            }

            var easing = new Windows.UI.Xaml.Media.Animation.CubicEase { EasingMode = Windows.UI.Xaml.Media.Animation.EasingMode.EaseOut };
            var duration = new Duration(TimeSpan.FromMilliseconds(320));

            var fade = new Windows.UI.Xaml.Media.Animation.DoubleAnimation
            {
                From = 0,
                To = toOpacity,
                Duration = duration,
                EasingFunction = easing
            };
            var slide = new Windows.UI.Xaml.Media.Animation.DoubleAnimation
            {
                From = fromOffset,
                To = 0,
                Duration = duration,
                EasingFunction = easing
            };

            Storyboard.SetTarget(fade, element);
            Storyboard.SetTargetProperty(fade, "Opacity");
            Storyboard.SetTarget(slide, element);
            Storyboard.SetTargetProperty(slide, "(UIElement.RenderTransform).(TranslateTransform.Y)");

            var storyboard = new Storyboard();
            storyboard.Children.Add(fade);
            storyboard.Children.Add(slide);
            storyboard.Begin();
            if (element is FrameworkElement frameworkElement)
            {
                _animations[frameworkElement] = storyboard;
            }
        }

        private void FadeIn(Windows.UI.Xaml.UIElement element, double fromOpacity, double toOpacity, uint milliseconds = 280)
        {
            if (element == null)
            {
                return;
            }

            element.Opacity = fromOpacity;
            var fade = new Windows.UI.Xaml.Media.Animation.DoubleAnimation
            {
                From = fromOpacity,
                To = toOpacity,
                Duration = new Duration(TimeSpan.FromMilliseconds(milliseconds)),
                EasingFunction = new Windows.UI.Xaml.Media.Animation.CubicEase { EasingMode = Windows.UI.Xaml.Media.Animation.EasingMode.EaseOut }
            };
            Storyboard.SetTarget(fade, element);
            Storyboard.SetTargetProperty(fade, "Opacity");
            var storyboard = new Storyboard();
            storyboard.Children.Add(fade);
            storyboard.Begin();
            if (element is FrameworkElement frameworkElement)
            {
                _animations[frameworkElement] = storyboard;
            }
        }

        /// <summary>Writes the current line into the lyric text (plain, no timings).</summary>
        private void SetCurrentLine(string text)
        {
            if (_karaokeText == text)
            {
                return;
            }

            _karaokeText = text;
            LyricCurBase.Text = text;
            LyricCurFill.Text = text;
            ResetFillClip();
        }

        private void ResetFillClip()
        {
            LyricCurFill.Clip = new RectangleGeometry { Rect = new Rect(0, 0, 0, 0) };
        }

        /// <summary>
        /// YouTube-Music style karaoke: the bright copy of the line is clipped to the
        /// fraction already sung, so the highlight sweeps across letter by letter.
        /// The text itself is rewritten only when the line changes; every tick just
        /// resizes the clip rectangle.
        /// </summary>
        private void SetCurrentLineWords(LyricLine line, double positionMs, long lineEndMs)
        {
            if (_karaokeText != line.Text)
            {
                _karaokeText = line.Text;
                LyricCurBase.Text = line.Text;
                LyricCurFill.Text = line.Text;
                ResetFillClip();
            }
            UpdateFillClip(SungFraction(line, positionMs, lineEndMs));
        }

        /// <summary>
        /// How much of the line is sung: word timings give it per letter (partial words
        /// interpolate), without timings the line fills linearly across its span.
        /// </summary>
        private static double SungFraction(LyricLine line, double positionMs, long lineEndMs)
        {
            if (line.Words.Count > 0)
            {
                int total = 0;
                int sung = 0;
                for (int i = 0; i < line.Words.Count; i++)
                {
                    var word = line.Words[i];
                    int len = word.Text.Length;
                    total += len;
                    // A missing end time arrives as 0, which used to mark the word
                    // instantaneously sung. Fall back to the next word's start
                    // (or the line end) instead of the 0 default.
                    long wordEnd = word.EndMs > word.TimeMs
                        ? word.EndMs
                        : (i + 1 < line.Words.Count ? line.Words[i + 1].TimeMs : lineEndMs);
                    if (positionMs >= wordEnd)
                    {
                        sung += len;
                    }
                    else if (positionMs > word.TimeMs && wordEnd > word.TimeMs)
                    {
                        sung += (int)(len * (positionMs - word.TimeMs) / (wordEnd - word.TimeMs));
                    }
                }
                if (total == 0)
                {
                    return 0;
                }
                return Math.Max(0, Math.Min(1, (double)sung / total));
            }

            if (lineEndMs <= line.TimeMs)
            {
                return positionMs >= line.TimeMs ? 1 : 0;
            }
            return Math.Max(0, Math.Min(1, (positionMs - line.TimeMs) / (lineEndMs - line.TimeMs)));
        }

        private void UpdateFillClip(double fraction)
        {
            double width = LyricCurBase.ActualWidth;
            double height = LyricCurBase.ActualHeight;
            if (width <= 0 || height <= 0)
            {
                return;
            }

            fraction = Math.Max(0, Math.Min(1, fraction));
            var rect = new Rect(0, 0, fraction * width, height);
            if (LyricCurFill.Clip is RectangleGeometry clip)
            {
                clip.Rect = rect;
            }
            else
            {
                LyricCurFill.Clip = new RectangleGeometry { Rect = rect };
            }
        }

        private static void SetLyricText(TextBlock block, string text)
        {
            if (block.Text != text)
            {
                block.Text = text;
            }
        }

        // ---------------------------------------------------------------- jump to a line

        private async void LyricPrev_Tapped(object sender, TappedRoutedEventArgs e)
        {
            await JumpToLineAsync(_prevIndex);
        }

        private async void LyricCur_Tapped(object sender, TappedRoutedEventArgs e)
        {
            await JumpToLineAsync(_curIndex);
        }

        private async void LyricNext_Tapped(object sender, TappedRoutedEventArgs e)
        {
            await JumpToLineAsync(_nextIndex);
        }

        /// <summary>
        /// Moves the track to the moment the clicked lyric line belongs to, so a line that is
        /// still ahead can be reached without scrubbing the progress bar.
        /// </summary>
        private async Task JumpToLineAsync(int index)
        {
            if (index < 0 || index >= _lyrics.Count || _durationSeconds <= 0)
            {
                return;
            }

            long positionMs = _lyrics[index].TimeMs;
            if (positionMs < 0)
            {
                return;
            }

            long durationMs = (long)Math.Round(_durationSeconds * 1000);
            if (positionMs >= durationMs)
            {
                return;
            }

            try
            {
                var uri = new Uri($"{BaseApi}/api/seek-position?positionMs={positionMs}&durationMs={durationMs}");
                using (var content = new StringContent(string.Empty))
                {
                    using (var response = await _seekHttp.PostAsync(uri, content, _cts.Token))
                    {
                        if (response.IsSuccessStatusCode)
                        {
                            await FetchTrackAsync();
                        }
                    }
                }
            }
            catch (Exception ex)
            {
                SeekLog.Write($"jump to line {index} failed: {ex.Message}");
            }
        }

        private void UpdateProgress(JsonObject json)
        {
            double durationSeconds = JNumber(json, "durationMs", 0) / 1000.0;
            double positionSeconds = JNumber(json, "positionMs", 0) / 1000.0;

            if (durationSeconds <= 0)
            {
                ProgressPanel.Visibility = Visibility.Collapsed;
                _durationSeconds = 0;
                _positionMs = 0;
                _positionSeconds = 0;
                _seekSeconds = 0;
                _isSeeking = false;
                if (PositionText != null) PositionText.Text = FormatTime(0);
                if (DurationText != null) DurationText.Text = FormatTime(0);
                UpdateSeekThumb();
                return;
            }

            ProgressPanel.Visibility = Visibility.Visible;
            TrackProgress.Maximum = Math.Max(durationSeconds, 0.1);
            _durationSeconds = durationSeconds;
            _positionMs = positionSeconds * 1000.0;
            _positionStampUtc = DateTime.UtcNow;

            if (!_isSeeking)
            {
                _positionSeconds = Math.Max(0, Math.Min(durationSeconds, positionSeconds));
                TrackProgress.Value = _positionSeconds;
            }

            PositionText.Text = FormatTime(_isSeeking ? _seekSeconds : _positionSeconds);
            DurationText.Text = FormatTime(durationSeconds);
            UpdateSeekThumb();
        }

        private void SeekVisual_SizeChanged(object sender, SizeChangedEventArgs e)
        {
            UpdateSeekThumb();
        }

        private void UpdateSeekThumb()
        {
            if (SeekThumb == null || TrackProgress == null || _durationSeconds <= 0)
            {
                return;
            }

            double width = TrackProgress.ActualWidth;
            double thumbWidth = SeekThumb.Width;
            if (width <= thumbWidth)
            {
                SeekThumb.Margin = new Thickness(0, 0, 0, 0);
                return;
            }

            double shown = _isSeeking ? _seekSeconds : _positionSeconds;
            double ratio = Math.Max(0, Math.Min(1, shown / _durationSeconds));
            SeekThumb.Margin = new Thickness(ratio * (width - thumbWidth), 0, 0, 0);
        }

        private void SeekVisual_PointerPressed(object sender, PointerRoutedEventArgs e)
        {
            if (_durationSeconds <= 0)
            {
                SeekLog.Write("pointerPressed ignored: no duration");
                return;
            }

            _isSeeking = true;
            bool captured = SeekVisual.CapturePointer(e.Pointer);
            if (!UpdateSeekFromPointer(e))
            {
                // Layout not ready: do not start a seek with a stale position.
                _isSeeking = false;
                SeekLog.Write("pointerPressed ignored: control not measured yet");
                e.Handled = true;
                return;
            }

            SeekLog.Write($"pointerPressed id={e.Pointer.PointerId} inContact={e.Pointer.IsInContact} captured={captured} x={e.GetCurrentPoint(SeekVisual).Position.X:F1} width={SeekVisual.ActualWidth:F1} seek={_seekSeconds:F1}s");
            e.Handled = true;
        }

        private void SeekVisual_PointerMoved(object sender, PointerRoutedEventArgs e)
        {
            if (!_isSeeking)
            {
                return;
            }

            UpdateSeekFromPointer(e);
            e.Handled = true;
        }

        private async void SeekVisual_PointerReleased(object sender, PointerRoutedEventArgs e)
        {
            if (!_isSeeking)
            {
                SeekLog.Write("pointerReleased ignored: not seeking");
                return;
            }

            SeekVisual.ReleasePointerCapture(e.Pointer);
            SeekLog.Write($"pointerReleased seek={_seekSeconds:F1}s");
            await CompleteSeekAsync();
            e.Handled = true;
        }

        private void SeekVisual_PointerCanceled(object sender, PointerRoutedEventArgs e)
        {
            if (!_isSeeking)
            {
                return;
            }

            _isSeeking = false;
            TrackProgress.Value = _positionSeconds;
            PositionText.Text = FormatTime(_positionSeconds);
            UpdateSeekThumb();
        }

        private async void SeekVisual_PointerCaptureLost(object sender, PointerRoutedEventArgs e)
        {
            await CompleteSeekAsync();
        }

        /// <summary>Maps the pointer X inside the track onto a track position.
        /// Returns false when the drag cannot be mapped (not measured yet): the press
        /// then must not start a seek, or CompleteSeekAsync sends a stale value.</summary>
        private bool UpdateSeekFromPointer(PointerRoutedEventArgs e)
        {
            double width = SeekVisual.ActualWidth;
            if (width <= 0 || _durationSeconds <= 0)
            {
                return false;
            }

            var point = e.GetCurrentPoint(SeekVisual);
            double ratio = Math.Max(0, Math.Min(1, point.Position.X / width));
            _seekSeconds = ratio * _durationSeconds;

            TrackProgress.Value = _seekSeconds;
            PositionText.Text = FormatTime(_seekSeconds);
            UpdateSeekThumb();
            return true;
        }

        private async Task CompleteSeekAsync()
        {
            if (!_isSeeking)
            {
                return;
            }

            _isSeeking = false;
            long positionMs = (long)Math.Round(_seekSeconds * 1000);
            long durationMs = (long)Math.Round(_durationSeconds * 1000);
            SeekLog.Write($"seek start positionMs={positionMs} durationMs={durationMs}");
            try
            {
                var uri = new Uri($"{BaseApi}/api/seek-position?positionMs={positionMs}&durationMs={durationMs}");
                using (var content = new StringContent(string.Empty))
                {
                    // _seekHttp has the 10s timeout: a seek can take far longer than the 2s
                    // of the polling client, and a timeout here would hide an applied seek.
                    using (var response = await _seekHttp.PostAsync(uri, content, _cts.Token))
                    {
                        SeekLog.Write($"seek response status={(int)response.StatusCode}");
                        if (response.IsSuccessStatusCode)
                        {
                            await FetchTrackAsync();
                        }
                    }
                }
            }
            catch (Exception ex)
            {
                SeekLog.Write($"seek failed: {ex.GetType().Name}: {ex.Message}");
            }
        }

        /// <summary>
        /// Appends widget diagnostics next to the package install folder so seek input problems can
        /// be diagnosed from the PC instead of guessed at - Game Bar gives widgets no console.
        /// </summary>
        private static class SeekLog
        {
            private static readonly object Gate = new object();

            // Synchronous small append via System.IO: no WinRT async storage on the UI
            // thread (which deadlocked), and the whole size-check + append happens
            // under one lock (no TOCTOU between concurrent callers).
            public static void Write(string message)
            {
                try
                {
                    string dir = Windows.Storage.ApplicationData.Current.LocalFolder.Path;
                    string path = System.IO.Path.Combine(dir, "widget.log");
                    lock (Gate)
                    {
                        var info = new System.IO.FileInfo(path);
                        if (info.Exists && info.Length > 1_000_000)
                        {
                            info.Delete();
                        }

                        System.IO.File.AppendAllText(path, $"{DateTime.Now:HH:mm:ss.fff} {message}\r\n", new System.Text.UTF8Encoding(false));
                    }
                }
                catch
                {
                }
            }
        }

        private static string FormatTime(double seconds)
        {
            if (double.IsNaN(seconds) || double.IsInfinity(seconds) || seconds < 0)
            {
                seconds = 0;
            }

            long total = (long)Math.Round(seconds);
            if (total < 0)
            {
                total = 0;
            }

            if (total >= 3600)
            {
                return $"{total / 3600}:{(total % 3600) / 60:00}:{total % 60:00}";
            }

            return $"{total / 60}:{total % 60:00}";
        }

        private async void PlayPause_Click(object sender, RoutedEventArgs e)
        {
            await SendCommandAsync("play-pause");
        }

        private async void Prev_Click(object sender, RoutedEventArgs e)
        {
            await SendCommandAsync("prev");
        }

        private async void Next_Click(object sender, RoutedEventArgs e)
        {
            await SendCommandAsync("next");
        }

        private async void Like_Click(object sender, RoutedEventArgs e)
        {
            try
            {
                bool want = !_isLiked.GetValueOrDefault(false);
                using (var content = new StringContent(string.Empty))
                {
                    using (var response = await _seekHttp.PostAsync(
                        new Uri($"{BaseApi}/api/like?value={want.ToString().ToLowerInvariant()}"), content, _cts.Token))
                    {
                        if (response.IsSuccessStatusCode)
                        {
                            var body = await GetUtf8StringAsync(response, _cts.Token);
                            if (JsonObject.TryParse(body, out JsonObject json) &&
                                json.TryGetValue("track", out var trackValue) &&
                                trackValue.ValueType == JsonValueType.Object)
                            {
                                ApplyTrackData(trackValue.GetObject());
                            }
                            else
                            {
                                await FetchTrackAsync();
                            }
                        }
                    }
                }
            }
            catch (Exception ex)
            {
                SeekLog.Write($"like failed: {ex.Message}");
            }
        }

        private void UpdateLikeButton()
        {
            if (!_isLiked.HasValue)
            {
                LikeButton.Visibility = Visibility.Collapsed;
                return;
            }
            LikeButton.Visibility = Visibility.Visible;
            LikeGlyph.Foreground = _isLiked.Value
                ? new SolidColorBrush(Color.FromArgb(255, 229, 72, 77))
                : new SolidColorBrush(Color.FromArgb(255, 209, 213, 219));
        }

        private async void VolUp_Click(object sender, RoutedEventArgs e)
        {
            await SendCommandAsync("vol-up");
        }

        private async void VolDown_Click(object sender, RoutedEventArgs e)
        {
            await SendCommandAsync("vol-down");
        }

        private async void Refresh_Click(object sender, RoutedEventArgs e)
        {
            await FetchTrackAsync();
        }

        private async Task SendCommandAsync(string endpoint)
        {
            try
            {
                using (var content = new StringContent(string.Empty))
                {
                    using (var response = await _seekHttp.PostAsync(new Uri($"{BaseApi}/api/{endpoint}"), content, _cts.Token))
                    {
                        if (response.IsSuccessStatusCode)
                        {
                            var body = await GetUtf8StringAsync(response, _cts.Token);
                            if (JsonObject.TryParse(body, out JsonObject json))
                            {
                                ApplyTrackData(json);
                            }
                        }
                    }
                }
            }
            catch (Exception ex)
            {
                SeekLog.Write($"command {endpoint} failed: {ex.Message}");
            }
        }
    }
}

