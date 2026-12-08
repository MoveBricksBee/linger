// Task Scheduler entry point: a GUI process must create the PowerShell worker
// with CREATE_NO_WINDOW. PowerShell's -WindowStyle Hidden alone can still open
// a Windows Terminal window when that is the default console host.
using System;
using System.Diagnostics;
using System.IO;
using System.Text;

internal static class LingerHiddenWorker
{
    private static string Quote(string value)
    {
        var result = new StringBuilder("\"");
        int slashes = 0;
        foreach (char c in value)
        {
            if (c == '\\') { slashes++; continue; }
            result.Append('\\', c == '"' ? slashes * 2 + 1 : slashes);
            result.Append(c);
            slashes = 0;
        }
        result.Append('\\', slashes * 2);
        return result.Append('"').ToString();
    }

    private static int Main(string[] args)
    {
        try
        {
            var arguments = new StringBuilder();
            foreach (string arg in args) arguments.Append(Quote(arg)).Append(' ');
            var start = new ProcessStartInfo
            {
                FileName = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.System),
                    @"WindowsPowerShell\v1.0\powershell.exe"),
                Arguments = arguments.ToString(),
                UseShellExecute = false,
                CreateNoWindow = true,
                WindowStyle = ProcessWindowStyle.Hidden
            };
            using (var worker = Process.Start(start))
            {
                worker.WaitForExit();
                return worker.ExitCode;
            }
        }
        catch (Exception error)
        {
            for (int i = 0; i + 1 < args.Length; i++)
                if (String.Equals(args[i], "-ReportPath", StringComparison.OrdinalIgnoreCase))
                    try { File.WriteAllText(args[i + 1] + ".bootstrap-error.log", error.ToString()); }
                    catch { }
            return 1;
        }
    }
}
