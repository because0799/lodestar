# Who draws on the graphics card while runs are measured: with ray tracing the game alone keeps the
# card about 98 % busy, so another program that draws (a 3D editor at work, a browser with video) makes its frames
# longer and uneven, and a timing run taken then says nothing about the layer.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File gpu_watch.ps1 <name> [<seconds between samples>]
#
# Every <seconds> (10) it writes to logs\gpu_<name>.csv: the time, the game's share of the card's 3D engines,
# the share of everything else, and the other programs over 1 %. It makes the file .gpu_watch_on beside
# itself when it starts and ends when that file is gone: remove it to stop the watch.
param([string]$Name = "run", [int]$Every = 10)
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$flag = Join-Path $here ".gpu_watch_on"
New-Item -ItemType Directory -Force -Path (Join-Path $here "logs") | Out-Null
if (-not (Test-Path $flag)) { New-Item -ItemType File -Path $flag | Out-Null }
$out = Join-Path $here ("logs\gpu_" + $Name + ".csv")
# (Numbers with a point whatever the system's language: a decimal comma would split the columns.)
$inv = [Globalization.CultureInfo]::InvariantCulture
"time,game_percent,others_percent,others" | Out-File -FilePath $out -Encoding ascii
while (Test-Path $flag) {
    try {
        $samples = (Get-Counter '\GPU Engine(*engtype_3D)\Utilization Percentage' -ErrorAction Stop).CounterSamples
        $by = @{}
        foreach ($s in $samples) {
            if ($s.CookedValue -le 0) { continue }
            $id = [int]($s.InstanceName -replace '.*pid_(\d+)_.*', '$1')
            if (-not $by.ContainsKey($id)) { $by[$id] = 0.0 }
            $by[$id] += $s.CookedValue
        }
        $game = 0.0; $rest = 0.0; $names = @()
        foreach ($id in $by.Keys) {
            $p = Get-Process -Id $id -ErrorAction SilentlyContinue
            $n = if ($p) { $p.ProcessName } else { "pid$id" }
            if ($n -like "victory*") { $game += $by[$id] }
            else {
                $rest += $by[$id]
                if ($by[$id] -gt 1) { $names += [string]::Format($inv, "{0} {1:F1}", $n, $by[$id]) }
            }
        }
        $line = [string]::Format($inv, "{0},{1:F1},{2:F1},{3}", (Get-Date -Format "HH:mm:ss"), $game, $rest, ($names -join "; "))
        Add-Content -Path $out -Value $line -Encoding ascii
    } catch { }
    Start-Sleep -Seconds $Every
}
