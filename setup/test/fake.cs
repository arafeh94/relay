// The test's stand-in for relay.exe. As a new version (its name in FAIL): says the right version, then breaks half way through `install`.
// As an installed one: only writes down what it was asked, because `relay uninstall` would touch the real Claude Code profiles.
using System; using System.IO; using System.Reflection;
[assembly: AssemblyFileVersion("0.4.0.0")]
static class P {
    static int Main(string[] a) {
        var t = Environment.GetEnvironmentVariable("RELAY_SETUP_TEST"); var line = string.Join(" ", a);
        File.AppendAllText(Path.Combine(t, "fake.txt"), line + "\n");
        if (line == "--version") { Console.WriteLine("relay 0.4.0"); return 0; }
        if (a.Length > 0 && a[0] == "tasks") { Console.WriteLine(File.Exists(Path.Combine(t, "busy")) ? "{\"tasks\":[{\"state\":\"running\"},{\"state\":\"done\"}]}" : "{\"tasks\":[]}"); return 0; }
        if (a.Length > 0 && a[0] == "install") {
            var bin = Path.Combine(Environment.GetEnvironmentVariable("RELAY_HOME"), "bin");
            foreach (var f in new[] { "relay.exe", "relayw.exe" }) if (File.Exists(Path.Combine(bin, f))) File.Move(Path.Combine(bin, f), Path.Combine(bin, f + ".old-1"));
            File.WriteAllText(Path.Combine(bin, "relay.exe"), "half"); Console.WriteLine("no room on the disk"); return 1;
        }
        return 0;
    }
}
