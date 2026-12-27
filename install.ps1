<#
.SYNOPSIS
    Installs Relay on Windows.

.DESCRIPTION
    Downloads the latest Relay release (or -Version), checks its SHA-256, and runs its own
    `relay install`. Afterwards Relay's command is %LOCALAPPDATA%\Relay\bin\relay.cmd.

    Smart App Control blocks relay.exe until releases are signed: the installer stops when it is on.

    An old install of Relay's Node.js runtime (0.3.0 and before) is replaced: its files and
    autostart entry are removed; config, keys, providers and the database are kept.

    Examples:
      irm https://raw.githubusercontent.com/arafeh94/relay/main/install.ps1 | iex
      .\install.ps1 -From .\target\release      # a local build instead of a download

    RELAY_HOME, when set, is the data folder instead of %LOCALAPPDATA%\Relay (for tests).

.PARAMETER Version
    Release tag to install (v0.2.0). Default: the latest release.
.PARAMETER From
    Install from this unpacked build instead of downloading: a folder holding relay.exe and
    relayw.exe.
.PARAMETER NoAutostart
    Don't start Relay at login (passes --no-autostart).
.PARAMETER NoClaude
    Don't add Relay and its skill to Claude Code (passes --no-claude).
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [string]$From = '',
    [switch]$NoAutostart,
    [switch]$NoClaude
)

function Install-Relay {
    param([string]$Version, [string]$From, [bool]$NoAutostart, [bool]$NoClaude)

    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'   # Windows PowerShell's progress bar slows downloads a lot
    $repo = 'arafeh94/relay'

    function Say([string]$text) { Write-Host $text }
    function Note([string]$text) { Write-Host $text -ForegroundColor Yellow }
    function Fail([string]$text) { throw "Relay install stopped: $text" }

    # ---------- where ----------
    $dataDir = if ($env:RELAY_HOME) { $env:RELAY_HOME } else { Join-Path $env:LOCALAPPDATA 'Relay' }
    $dataDir = [IO.Path]::GetFullPath($dataDir).TrimEnd('\')
    $binDir = Join-Path $dataDir 'bin'
    $nodeDir = Join-Path $dataDir 'node'
    $relayCmd = Join-Path $binDir 'relay.cmd'

    # ---------- can relay.exe run here ----------
    $sac = $null
    try { $sac = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\CI\Policy' -Name VerifiedAndReputablePolicyState -ErrorAction Stop).VerifiedAndReputablePolicyState } catch { }
    if ($sac -eq 1) { Fail "Smart App Control is on: it blocks relay.exe, which is not signed yet. Nothing was changed; wait for signed releases." }
    if ($sac -eq 2) { Note "Smart App Control is in evaluation mode. If Windows turns it on later, it will block relay.exe until releases are signed." }

    $work = $null
    try {
        # ---------- the package ----------
        if ($From) {
            $src = [IO.Path]::GetFullPath($From)
            Say "Source: $src (local build)"
        } else {
            $work = Join-Path ([IO.Path]::GetTempPath()) ("relay-install-" + [guid]::NewGuid().ToString('N'))
            New-Item -ItemType Directory -Path $work | Out-Null
            $src = Get-RelayRelease -Repo $repo -Version $Version -Work $work
        }
        foreach ($f in 'relay.exe', 'relayw.exe') {
            if (-not (Test-Path -LiteralPath (Join-Path $src $f))) { Fail "$f is missing in $src." }
        }

        # ---------- what is installed now ----------
        $oldNode = Test-NodeInstall -BinDir $binDir -NodeDir $nodeDir

        # Stop the service of this data folder, so the new version is the one that runs.
        Stop-RelayService -DataDir $dataDir

        if ($oldNode) {
            Say "Replacing Relay's old Node.js runtime (config, keys, providers and the database are kept)."
            Remove-NodeInstall -NodeDir $nodeDir -DataDir $dataDir
        }
        # Copies of relay.exe renamed away because they were running.
        Get-ChildItem -LiteralPath $binDir -Filter '*.exe.old-*' -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue

        # ---------- install ----------
        $flags = @()
        if ($NoAutostart) { $flags += '--no-autostart' }
        if ($NoClaude) { $flags += '--no-claude' }
        Say ""
        & (Join-Path $src 'relay.exe') install @flags
        $code = $LASTEXITCODE

        # The service `relay install` started inherited this shell's handles (its output pipe, when a
        # tool or agent runs this script), and a caller waiting for that pipe to close would hang for
        # as long as Relay runs. Start it again the way autostart does, through ShellExecute, which
        # passes no handles on.
        Stop-RelayService -DataDir $dataDir -Quiet
        if ($code -ne 0) { Fail "``relay install`` failed (exit code $code): see the lines above." }
        Start-RelayService -DataDir $dataDir

        # ---------- check ----------
        if (-not (Test-Path -LiteralPath $relayCmd)) {
            # Releases before 0.2.0 don't write it.
            [IO.File]::WriteAllText($relayCmd, "@`"%~dp0relay.exe`" %*`r`n")
        }
        if (-not (Test-Path -LiteralPath $relayCmd)) { Fail "$relayCmd was not written." }
        $v = (& $relayCmd --version | Out-String).Trim()
        if ($v -notmatch '^relay \d+\.\d+\.\d+( \(rust\))?$') { Fail "$relayCmd --version says '$v', expected relay <version>." }
        Say ""
        Say "Installed $v."
        Say "Command: $relayCmd   (try: & `"$relayCmd`" key list)"
        if ($oldNode) {
            if ($NoClaude) { Note "-NoClaude: a Claude Code entry the Node.js runtime wrote was left as it is; run this installer again without -NoClaude to replace it." }
            $creds = @(Get-ChildItem -LiteralPath (Join-Path $dataDir 'providers') -Filter '*.toml' -ErrorAction SilentlyContinue |
                Select-String -Pattern 'cred:([A-Za-z0-9_./:-]+)' -AllMatches | ForEach-Object { $_.Matches } | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
            if ($creds.Count -gt 0) {
                Note "Secrets are now read from Windows Credential Manager, not $dataDir\secrets.json. Store these again: $(($creds | ForEach-Object { "relay.cmd secret set $_" }) -join '; ')"
            }
        }
    } finally {
        if ($work) { Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue }
    }
}

# Download the zip and .sha256 from a release, check the hash, unpack. Returns the folder.
function Get-RelayRelease([string]$Repo, [string]$Version, [string]$Work) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $headers = @{ 'User-Agent' = 'relay-install'; 'Accept' = 'application/vnd.github+json' }
    if ($Version) {
        $tag = if ($Version.StartsWith('v')) { $Version } else { "v$Version" }
        $api = "https://api.github.com/repos/$Repo/releases/tags/$tag"
    } else {
        $api = "https://api.github.com/repos/$Repo/releases/latest"
    }
    try { $rel = Invoke-RestMethod -Uri $api -Headers $headers -UseBasicParsing } catch { throw "Relay install stopped: can't read the release from $api ($($_.Exception.Message))." }
    $suffix = '-windows-x64.zip'
    $zip = $rel.assets | Where-Object { $_.name -like "relay-*$suffix" } | Select-Object -First 1
    if (-not $zip) { throw "Relay install stopped: release $($rel.tag_name) has no Windows package (relay-*$suffix). Pick a newer -Version." }
    $sum = $rel.assets | Where-Object { $_.name -eq "$($zip.name).sha256" } | Select-Object -First 1
    if (-not $sum) { throw "Relay install stopped: release $($rel.tag_name) has no $($zip.name).sha256." }
    Write-Host "Downloading $($zip.name) ($($rel.tag_name))..."
    $zipPath = Join-Path $Work $zip.name
    Invoke-WebRequest -Uri $zip.browser_download_url -OutFile $zipPath -Headers @{ 'User-Agent' = 'relay-install' } -UseBasicParsing
    Invoke-WebRequest -Uri $sum.browser_download_url -OutFile "$zipPath.sha256" -Headers @{ 'User-Agent' = 'relay-install' } -UseBasicParsing
    $want = ((Get-Content -LiteralPath "$zipPath.sha256" -Raw).Trim() -split '\s+')[0].ToLowerInvariant()
    $got = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($want -ne $got) { throw "Relay install stopped: checksum mismatch for $($zip.name) (expected $want, got $got). Nothing was installed." }
    Write-Host "Checksum OK."
    Unblock-File -LiteralPath $zipPath -ErrorAction SilentlyContinue
    $dest = Join-Path $Work 'relay'
    Expand-Archive -LiteralPath $zipPath -DestinationPath $dest -Force
    return $dest
}

# Is Relay's old Node.js runtime what bin\relay.cmd runs (or, without a relay.cmd, what is there)?
function Test-NodeInstall([string]$BinDir, [string]$NodeDir) {
    $cmd = Join-Path $BinDir 'relay.cmd'
    if (Test-Path -LiteralPath $cmd) { return (Get-Content -LiteralPath $cmd -Raw) -match 'relay\.js' }
    return -not (Test-Path -LiteralPath (Join-Path $BinDir 'relay.exe')) -and (Test-Path -LiteralPath (Join-Path $NodeDir 'dist\relay.js'))
}

function Get-RelayPort([string]$DataDir) {
    $toml = Join-Path $DataDir 'relay.toml'
    if (Test-Path -LiteralPath $toml) {
        $m = Select-String -LiteralPath $toml -Pattern '^\s*port\s*=\s*(\d+)' | Select-Object -First 1
        if ($m) { return [int]$m.Matches[0].Groups[1].Value }
    }
    return 4791
}

function Test-RelayHealth([int]$Port) {
    try {
        $r = Invoke-WebRequest -Uri "http://127.0.0.1:$Port/health" -UseBasicParsing -TimeoutSec 2
        return $r.StatusCode -eq 200 -and $r.Content -match '"relay"'
    } catch { return $false }
}

# Stop this data folder's service and its supervisor (an old Node.js install too). Agent tasks run in their
# own processes and are picked up again by the next service; stdio shims reconnect.
function Stop-RelayService([string]$DataDir, [switch]$Quiet) {
    $bin = (Join-Path $DataDir 'bin') + '\'
    $script = Join-Path $DataDir 'node\dist\relay.js'
    $all = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue)
    $mine = @($all | Where-Object {
        $exe = [string]$_.ExecutablePath
        $line = [string]$_.CommandLine
        $rust = $exe.StartsWith($bin, [StringComparison]::OrdinalIgnoreCase) -and ($_.Name -ieq 'relayw.exe' -or $line -match '\sserve"?\s*$')
        $node = $line.IndexOf($script, [StringComparison]::OrdinalIgnoreCase) -ge 0 -and $line -match '\s(relayw|serve)"?\s*$'
        $rust -or $node
    })
    if ($mine.Count -gt 0) {
        # Supervisors first, or they start `serve` again.
        $sup = @($mine | Where-Object { $_.Name -ieq 'relayw.exe' -or [string]$_.CommandLine -match '\srelayw"?\s*$' })
        $srv = @($mine | Where-Object { $sup -notcontains $_ })
        foreach ($p in @($sup) + @($srv)) { Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue }
        if (-not $Quiet) { Write-Host "Stopped the running Relay service ($($mine.Count) process(es))." }
    }
    $port = Get-RelayPort $DataDir
    for ($i = 0; $i -lt 25 -and (Test-RelayHealth $port); $i++) { Start-Sleep -Milliseconds 200 }
    if (Test-RelayHealth $port) {
        throw ("Relay install stopped: a Relay service still answers on port $port and it was not started from $DataDir. " +
               "Stop it (close the window or process that runs it), then run this installer again.")
    }
}

# Start the installed service under its supervisor, as the login entry does (Start-Process without
# redirection uses ShellExecute: no handles inherited). Waits until it answers.
function Start-RelayService([string]$DataDir) {
    Start-Process -FilePath (Join-Path $DataDir 'bin\relayw.exe') -WorkingDirectory $DataDir
    $port = Get-RelayPort $DataDir
    for ($i = 0; $i -lt 75; $i++) {
        if (Test-RelayHealth $port) {
            Write-Host "Service: running on http://127.0.0.1:$port/mcp"
            return
        }
        Start-Sleep -Milliseconds 200
    }
    throw "Relay install stopped: Relay was installed but its service did not answer on port $port; see $DataDir\logs\relay.log."
}

# Remove the old Node.js runtime's program files and its autostart entry; data stays.
function Remove-NodeInstall([string]$NodeDir, [string]$DataDir) {
    if (Test-Path -LiteralPath $NodeDir) { Remove-Item -LiteralPath $NodeDir -Recurse -Force -ErrorAction SilentlyContinue }
    # The login entry, only if it starts this data folder's Relay.
    $runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $run = (Get-ItemProperty -Path $runKey -Name Relay -ErrorAction SilentlyContinue).Relay
    if ($run -and $run.IndexOf($DataDir + '\', [StringComparison]::OrdinalIgnoreCase) -ge 0) {
        Remove-ItemProperty -Path $runKey -Name Relay -ErrorAction SilentlyContinue
        Write-Host "Removed the Node.js runtime's autostart entry."
    }
}

Install-Relay -Version $Version -From $From -NoAutostart:$NoAutostart.IsPresent -NoClaude:$NoClaude.IsPresent
