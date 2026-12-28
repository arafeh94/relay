// The test's reg.exe: the same call, with HKCU\ in the test's own key. Every call is written down.
using System; using System.Diagnostics; using System.IO; using System.Linq;
static class P {
    static string Q(string a) { return a != "" && a.IndexOfAny(new[] { ' ', '"', '\t' }) < 0 ? a : "\"" + System.Text.RegularExpressions.Regex.Replace(a, "(\\\\*)(\"|$)", m => m.Groups[1].Value + m.Groups[1].Value + (m.Groups[2].Value == "" ? "" : "\\\"")) + "\""; }
    static int Main(string[] a) {
        var key = Environment.GetEnvironmentVariable("RELAY_SETUP_TEST_KEY"); var log = Environment.GetEnvironmentVariable("RELAY_SETUP_TEST");
        if (string.IsNullOrEmpty(key) || string.IsNullOrEmpty(log)) return 9; // never the real one
        a = a.Select(x => x.StartsWith("HKCU\\", StringComparison.OrdinalIgnoreCase) ? "HKCU\\" + key + "\\" + x.Substring(5) : x).ToArray();
        File.AppendAllText(Path.Combine(log, "reg.txt"), string.Join(" ", a) + "\n");
        var p = Process.Start(new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "reg.exe"), string.Join(" ", a.Select(Q))) { UseShellExecute = false });
        p.WaitForExit(); return p.ExitCode;
    }
}
