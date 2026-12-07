using System;
using System.IO;
using Microsoft.Extensions.Logging;

namespace ScrcpyBar.Bridge;

/// <summary>
/// Logs everything to %LOCALAPPDATA%\ScrcpyBar\bridge.log. In windowless mode the console
/// output is invisible, so a file logger is the only observable trace of the app.
/// File is rotated once it grows past 5 MB (previous file becomes bridge.old.log),
/// both at startup and while the process runs.
/// </summary>
public sealed class FileLoggerProvider : ILoggerProvider
{
    private const long MaxLogBytes = 5L * 1024 * 1024;
    private readonly object _gate = new();
    private StreamWriter _writer;
    private long _written;
    private readonly string _path;
    private readonly string _dir;

    public FileLoggerProvider()
    {
        _dir = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
            "ScrcpyBar");
        _path = Path.Combine(_dir, "bridge.log");

        try
        {
            Directory.CreateDirectory(_dir);
            RotateIfNeeded();
            _writer = new StreamWriter(_path, append: true) { AutoFlush = true };
            // Start from the size already on disk: counting only this process's
            // writes let an appended log reach ~10 MB before the first rotation.
            var existing = new FileInfo(_path);
            _written = existing.Exists ? existing.Length : 0;
        }
        catch
        {
            // Logging is best effort; a broken log destination must not break the bridge.
            _writer = StreamWriter.Null;
        }
    }

    public ILogger CreateLogger(string categoryName) => new FileLogger(this, categoryName);

    public void Dispose()
    {
        lock (_gate)
        {
            try
            {
                _writer.Dispose();
            }
            catch
            {
            }
        }
    }

    private void RotateIfNeeded()
    {
        try
        {
            var file = new FileInfo(_path);
            if (file.Exists && file.Length > MaxLogBytes)
            {
                var old = Path.Combine(_dir, "bridge.old.log");
                if (File.Exists(old))
                {
                    File.Delete(old);
                }

                file.MoveTo(old);
            }
        }
        catch
        {
        }
    }

    private void WriteLine(string line)
    {
        lock (_gate)
        {
            try
            {
                _writer.WriteLine(line);
                // Count bytes, not chars: Cyrillic lines are 2 bytes per char in UTF-8.
                _written += System.Text.Encoding.UTF8.GetByteCount(line) + 2;
                if (_written > MaxLogBytes)
                {
                    _writer.Dispose();
                    RotateIfNeeded();
                    _writer = new StreamWriter(_path, append: true) { AutoFlush = true };
                    _written = 0;
                }
            }
            catch
            {
            }
        }
    }

    private sealed class FileLogger(FileLoggerProvider owner, string categoryName) : ILogger
    {
        private readonly string _category = categoryName.Length > 40
            ? categoryName[^40..]
            : categoryName;

        public IDisposable? BeginScope<TState>(TState state) where TState : notnull => null;

        public bool IsEnabled(LogLevel logLevel) => logLevel >= LogLevel.Information;

        public void Log<TState>(
            LogLevel logLevel,
            EventId eventId,
            TState state,
            Exception? exception,
            Func<TState, Exception?, string> formatter)
        {
            try
            {
                var entry = $"{DateTime.Now:HH:mm:ss.fff} [{logLevel}] {_category}: {formatter(state, exception)}";
                owner.WriteLine(entry);
                if (exception != null)
                {
                    owner.WriteLine(exception.ToString());
                }
            }
            catch
            {
            }
        }
    }
}
