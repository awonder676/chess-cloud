# Runs a command on a hidden Windows desktop, so the windows it opens never appear on screen or
# take the keyboard. Everything it starts is ended with it. Exits with the command's exit code.
#
#   powershell -ExecutionPolicy Bypass -File scripts/run-hidden.ps1 '"C:\path\program.exe" arguments'
param([Parameter(Mandatory)][string]$CommandLine)
$ErrorActionPreference = 'Stop'

Add-Type @"
using System; using System.ComponentModel; using System.Runtime.InteropServices;
public static class Hidden {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct Startup {
    public int cb; public string r1, desktop, title; public int x, y, w, h, cw, ch, fill, flags;
    public short show, r2; public IntPtr r3, stdin, stdout, stderr; }
  [StructLayout(LayoutKind.Sequential)] struct Info { public IntPtr process, thread; public int pid, tid; }
  [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)] static extern IntPtr CreateDesktop(string n, IntPtr d, IntPtr m, int f, uint access, IntPtr s);
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool CreateProcess(string a, string c, IntPtr p, IntPtr t, bool inherit, uint flags, IntPtr e, string d, ref Startup s, out Info i);
  [DllImport("kernel32.dll")] static extern IntPtr GetStdHandle(int n);
  [DllImport("kernel32.dll")] static extern bool SetHandleInformation(IntPtr h, int mask, int flags);
  [DllImport("kernel32.dll")] static extern uint WaitForSingleObject(IntPtr h, uint ms);
  [DllImport("kernel32.dll")] static extern bool GetExitCodeProcess(IntPtr h, out int code);
  [DllImport("kernel32.dll")] static extern uint ResumeThread(IntPtr h);
  [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr CreateJobObject(IntPtr a, string n);
  [DllImport("kernel32.dll", SetLastError = true)] static extern bool SetInformationJobObject(IntPtr j, int c, byte[] info, int n);
  [DllImport("kernel32.dll", SetLastError = true)] static extern bool AssignProcessToJobObject(IntPtr j, IntPtr p);
  static void Check(bool ok) { if (!ok) throw new Win32Exception(); }
  public static int Run(string command) {
    var name = "talon-hidden-" + Guid.NewGuid().ToString("N");
    Check(CreateDesktop(name, IntPtr.Zero, IntPtr.Zero, 0, 0x10000000, IntPtr.Zero) != IntPtr.Zero);
    // Kill on close: nothing is left behind when this script ends, however it ends.
    var job = CreateJobObject(IntPtr.Zero, null);
    Check(job != IntPtr.Zero);
    var limits = new byte[IntPtr.Size == 8 ? 144 : 112];
    BitConverter.GetBytes(0x2000).CopyTo(limits, 16);
    Check(SetInformationJobObject(job, 9, limits, limits.Length));
    var s = new Startup { desktop = name, flags = 0x100 };
    s.cb = Marshal.SizeOf(typeof(Startup));
    s.stdin = GetStdHandle(-10); s.stdout = GetStdHandle(-11); s.stderr = GetStdHandle(-12);
    foreach (var h in new[] { s.stdin, s.stdout, s.stderr }) SetHandleInformation(h, 1, 1);
    Info i;
    Check(CreateProcess(null, command, IntPtr.Zero, IntPtr.Zero, true, 4, IntPtr.Zero, null, ref s, out i));
    Check(AssignProcessToJobObject(job, i.process));
    ResumeThread(i.thread);
    WaitForSingleObject(i.process, 0xFFFFFFFF);
    int code; GetExitCodeProcess(i.process, out code);
    return code;
  }
}
"@
exit [Hidden]::Run($CommandLine)
