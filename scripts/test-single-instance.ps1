# Checks that only one Talon runs at a time, and that a frozen, crashed or closing copy never
# blocks the next start. Uses throwaway folders through TALON_TEST_DIR, so it can run beside a
# Talon that is in use. Takes about 40 seconds, or longer on a busy PC. The windows open on a
# hidden desktop.
#
#   powershell -ExecutionPolicy Bypass -File scripts/test-single-instance.ps1 -Talon <Talon.exe> -Bridge <chess-cloud-bridge.exe>
param(
    [Parameter(Mandatory)][string]$Talon,
    [Parameter(Mandatory)][string]$Bridge,
    [switch]$Hidden # Set by the script itself.
)
$ErrorActionPreference = 'Stop'
if (-not $Hidden) {
    $Talon, $Bridge = (Resolve-Path $Talon).Path, (Resolve-Path $Bridge).Path
    & "$PSScriptRoot\run-hidden.ps1" "powershell -NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Talon `"$Talon`" -Bridge `"$Bridge`" -Hidden"
    exit $LASTEXITCODE
}
$root = Join-Path ([IO.Path]::GetTempPath()) "talon-instance-test-$PID"
$web = Join-Path $PSScriptRoot '../web'
$script:failed = 0

Add-Type @"
using System; using System.Text; using System.Runtime.InteropServices;
public static class Win {
  delegate bool Each(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(Each c, IntPtr l);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr GetProp(IntPtr h, string s);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern bool SetProp(long h, string s, long v);
  [DllImport("user32.dll")] public static extern bool IsIconic(long h);
  [DllImport("user32.dll")] public static extern bool ShowWindowAsync(long h, int c);
  [DllImport("user32.dll")] public static extern bool PostMessage(long h, uint m, long w, long l);
  [DllImport("user32.dll")] public static extern IntPtr SendMessage(long h, uint m, long w, long l);
  [DllImport("ntdll.dll")] public static extern int NtSuspendProcess(IntPtr p);
  public static bool Starting(long h) { return h != 0 && GetProp((IntPtr)h, "TalonStarting") != IntPtr.Zero; }
  // Handles are plain numbers here: PowerShell 5.1 can fail on IntPtr in a loop.
  // Exact titles only: "Talon" is the question box, "Talon Test ..." the main window.
  // Waiting is done here because long PowerShell 5.1 loops can fail with a type error.
  static bool Wait(int ms, Func<bool> check) {
    for (var clock = System.Diagnostics.Stopwatch.StartNew(); clock.ElapsedMilliseconds < ms; System.Threading.Thread.Sleep(30))
      if (check()) return true;
    return false;
  }
  public static long WaitFind(int pid, bool box, int ms) { long h = 0; Wait(ms, () => (h = Find(pid, box)) != 0); return h; }
  public static bool WaitMinimized(int pid, bool wanted, int ms) { return Wait(ms, () => IsIconic(Find(pid, false)) == wanted); }
  // Checked twice: a new window is visible for a moment before it is marked as starting.
  public static bool WaitReady(int pid, int ms) {
    Func<bool> ready = () => { var h = Find(pid, false); return h != 0 && !Starting(h); };
    return Wait(ms, () => { if (!ready()) return false; System.Threading.Thread.Sleep(150); return ready(); });
  }
  public static long Find(int pid, bool box) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, l) => {
      uint p; GetWindowThreadProcessId(h, out p);
      if (p != pid || !IsWindowVisible(h)) return true;
      var s = new StringBuilder(99); GetWindowText(h, s, 99);
      if (box ? s.ToString() != "Talon" : !s.ToString().StartsWith("Talon Test")) return true;
      found = h; return false;
    }, IntPtr.Zero);
    return (long)found;
  }
}
"@

function Start-Talon($folder = 'a') { Start-Process "$root\$folder\TalonOne.exe" -PassThru -WorkingDirectory "$root\$folder" }
function Get-Window($p) { [Win]::WaitFind($p.Id, $false, 2000) }
function Test-Ready($p, $ms = 25000) {
    [Win]::WaitReady($p.Id, $ms)
}
function Close-Window($p) { [void][Win]::PostMessage((Get-Window $p), 0x10, 0, 0) }
function Set-LowRam($on) { "{""disable_gpu"": $($on.ToString().ToLower())}" | Out-File "$env:TALON_TEST_DIR\data\desktop_settings.json" -Encoding ascii }
function Send-Answer($p, $id) {
    $box = [Win]::WaitFind($p.Id, $true, 25000)
    if ($box) { [void][Win]::PostMessage($box, 0x111, $id, 0) }
    [bool]$box
}
function Get-Bridge { @(Get-CimInstance Win32_Process -Filter "Name='chess-cloud-bridge.exe'" | Where-Object { $_.ExecutablePath -like "$root\*" } | ForEach-Object ProcessId) }
function Use-TestDir($name) {
    $env:TALON_TEST_DIR = "$root\$name"
    [void](New-Item -ItemType Directory "$root\$name\data", "$root\$name\local" -Force)
}
function Check($name, $ok) { if ($ok) { "[PASS] $name" } else { "[FAIL] $name"; $script:failed++ } }

$before = $env:TALON_TEST_DIR
try {
    foreach ($folder in 'a', 'b') {
        [void](New-Item -ItemType Directory "$root\$folder" -Force)
        Copy-Item $Talon "$root\$folder\TalonOne.exe"
        Copy-Item $Bridge "$root\$folder\chess-cloud-bridge.exe"
        Copy-Item $web "$root\$folder\web" -Recurse
    }
    Use-TestDir 'one'
    Set-LowRam $true
    $p = Start-Talon
    Check 'Talon starts' (Test-Ready $p)

    [void][Win]::ShowWindowAsync((Get-Window $p), 6)
    [void][Win]::WaitMinimized($p.Id, $true, 15000)
    $q = Start-Talon
    Check 'Opening it again restores the minimized window' ($q.WaitForExit(15000) -and -not $p.HasExited -and [Win]::WaitMinimized($p.Id, $false, 15000))
    Set-LowRam $false
    $q = Start-Talon 'b'
    Check 'So does a copy in another folder, with Low-RAM changed' ($q.WaitForExit(15000) -and -not $p.HasExited)

    $good = 0
    foreach ($i in 1..5) {
        Set-LowRam ($i % 2 -eq 1)
        Close-Window $p
        Start-Sleep -Milliseconds (40 * $i)
        $q = Start-Talon
        if ((Test-Ready $q) -and $p.WaitForExit(15000)) { $good++ }
        $p = $q
    }
    Check "Closing and quickly reopening works ($good of 5)" ($good -eq 5)

    $left = Get-Bridge
    Stop-Process -Id $p.Id -Force
    Set-LowRam $false
    $p = Start-Talon
    Check 'Starts right after a crash' (Test-Ready $p)
    $now = Get-Bridge
    Check 'Uses the background server the crash left behind' ($left.Count -eq 1 -and $now.Count -eq 1 -and $left[0] -eq $now[0])
    Close-Window $p
    Check 'Closing then stops that server too' ($p.WaitForExit(16000) -and (Get-Bridge).Count -eq 0)
    $p = Start-Talon
    Check 'Starts again after that' (Test-Ready $p)

    # What Windows sends when it shuts down, first cancelled and then for real.
    $h = Get-Window $p
    [void][Win]::SendMessage($h, 0x11, 0, 0)
    [void][Win]::SendMessage($h, 0x16, 0, 0)
    Check 'A cancelled Windows shutdown leaves it open' (-not $p.WaitForExit(1000) -and (Get-Bridge).Count -eq 1)
    [void][Win]::SendMessage($h, 0x16, 1, 0)
    Check 'A Windows shutdown ends it with its server' ($p.WaitForExit(15000) -and (Get-Bridge).Count -eq 0)
    $p = Start-Talon
    [void](Test-Ready $p)

    Use-TestDir 'two'
    Set-LowRam $true
    $other = Start-Talon 'b'
    Check 'A separate test copy runs beside it' ((Test-Ready $other) -and -not $p.HasExited)
    Close-Window $other
    [void]$other.WaitForExit(15000)
    $env:TALON_TEST_DIR = "$root\one"

    [void][Win]::NtSuspendProcess($p.Handle)
    $q = Start-Talon
    $asked = Send-Answer $q 7
    Check 'A frozen Talon is left alone when the answer is No' ($asked -and $q.WaitForExit(15000) -and -not $p.HasExited)
    $q = Start-Talon
    $asked = Send-Answer $q 6
    Check 'A frozen Talon is replaced when the answer is Yes' ($asked -and (Test-Ready $q) -and $p.HasExited)
    $p = $q

    $old = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() - 20
    [void][Win]::SetProp((Get-Window $p), 'TalonStarting', $old)
    $q = Start-Talon
    $asked = Send-Answer $q 6
    Check 'A start that never finished can be replaced' ($asked -and (Test-Ready $q) -and $p.HasExited)
} finally {
    $env:TALON_TEST_DIR = $before
    # Only this test's own copies, never a Talon that is in use.
    Get-CimInstance Win32_Process -Filter "Name='TalonOne.exe' or Name='chess-cloud-bridge.exe'" |
        Where-Object { $_.ExecutablePath -like "$root\*" } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    Start-Sleep 2
    Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
}
if ($script:failed) { "$($script:failed) failed."; exit 1 }
'All passed.'
