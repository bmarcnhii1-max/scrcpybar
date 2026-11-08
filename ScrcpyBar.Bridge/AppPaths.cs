using System;
using System.IO;

namespace ScrcpyBar.Bridge;

/// <summary>
/// Filesystem locations for the bridge. Mutable data (caches, logs, silence.wav) lives in
/// %LOCALAPPDATA%\ScrcpyBar so the exe can stay a truly single file wherever the user drops it,
/// including read-only install locations.
/// </summary>
public static class AppPaths
{
    public static string DataDir { get; } = ResolveDataDir();

    private static string ResolveDataDir()
    {
        string local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        string root = string.IsNullOrWhiteSpace(local)
            ? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData), "ScrcpyBar")
            : Path.Combine(local, "ScrcpyBar");
        return Path.GetFullPath(root);
    }

    public static string EnsureDataDir()
    {
        Directory.CreateDirectory(DataDir);
        return DataDir;
    }

    public static string DataSubDir(string name)
    {
        if (string.IsNullOrWhiteSpace(name) ||
            name.Contains("..", StringComparison.Ordinal) ||
            Path.IsPathRooted(name) ||
            name.Contains(Path.DirectorySeparatorChar) ||
            name.Contains(Path.AltDirectorySeparatorChar))
        {
            throw new ArgumentException("Invalid directory name.", nameof(name));
        }

        var dir = Path.Combine(EnsureDataDir(), name);
        Directory.CreateDirectory(dir);
        return dir;
    }
}
