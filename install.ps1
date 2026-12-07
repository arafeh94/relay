<#
.SYNOPSIS
    Installs Relay on Windows: the Rust runtime (relay.exe) or the Node.js runtime.

.DESCRIPTION
    Downloads the latest Relay release (or -Version), checks its SHA-256, and runs its own
    `relay install`. Afterwards Relay's command is %LOCALAPPDATA%\Relay\bin\relay.cmd, whichever
    runtime was chosen.

    Runtime (-Runtime, or $env:RELAY_RUNTIME when piped into iex):
      auto  Smart App Control on -> node, otherwise rust (the default)
      rust  relay.exe: the lightest. Blocked by Smart App Control until releases are signed.
      node  Relay on Node.js 22.5+ (installed with winget if missing): runs with Smart App
            Control on, uses about 50 MB of RAM.

    Run it again with the other runtime to switch: the running service is stopped, the other
    runtime's files and autostart entry are removed, and config, keys, providers and the
    database are kept.

    Examples:
      irm https://raw.githubusercontent.com/arafeh94/relay/main/install.ps1 | iex
      $env:RELAY_RUNTIME = 'node'; irm https://raw.githubusercontent.com/arafeh94/relay/main/install.ps1 | iex
      & ([scriptblock]::Create((irm https://raw.githubusercontent.com/arafeh94/relay/main/install.ps1))) -Runtime node
      .\install.ps1 -Runtime rust -From .\target\release      # a local build instead of a download

    RELAY_HOME, when set, is the data folder instead of %LOCALAPPDATA%\Relay (for tests).

.PARAMETER Runtime
    auto, rust or node. Default: $env:RELAY_RUNTIME, else auto.
.PARAMETER Version
    Release tag to install (v0.2.0). Default: the latest release.
.PARAMETER From
    Install from this unpacked build instead of downloading: a folder holding relay.exe and
    relayw.exe (rust), or dist\relay.js, package.json and node_modules (node).
.PARAMETER NoAutostart
    Don't start Relay at login (passes --no-autostart).
.PARAMETER NoClaude
    Don't add Relay and its skill to Claude Code (passes --no-claude).
#>
[CmdletBinding()]
param(
    [string]$Runtime = '',
    [string]$Version = '',
    [string]$From = '',
    [switch]$NoAutostart,
    [switch]$NoClaude
)

function Install-Relay {
    param([string]$Runtime, [string]$Version, [string]$From, [bool]$NoAutostart, [bool]$NoClaude)

    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'   # Windows PowerShell's progress bar slows downloads a lot
    $repo = 'arafeh94/relay'
    $minNode = [version]'22.5'

    function Say([string]$text) { Write-Host $text }
    function Note([string]$text) { Write-Host $text -ForegroundColor Yellow }
    function Fail([string]$text) { throw "Relay install stopped: $text" }

    # ---------- where ----------
    $dataDir = if ($env:RELAY_HOME) { $env:RELAY_HOME } else { Join-Path $env:LOCALAPPDATA 'Relay' }
    $dataDir = [IO.Path]::GetFullPath($dataDir).TrimEnd('\')
    $binDir = Join-Path $dataDir 'bin'
    $nodeDir = Join-Path $dataDir 'node'
    $relayCmd = Join-Path $binDir 'relay.cmd'

    # ---------- which runtime ----------
    if (-not $Runtime) { $Runtime = $env:RELAY_RUNTIME }
    if (-not $Runtime) { $Runtime = 'auto' }
    $Runtime = $Runtime.Trim().ToLowerInvariant()
    if (@('auto', 'rust', 'node') -notcontains $Runtime) { Fail "unknown runtime '$Runtime': use auto, rust or node." }

    $sac = $null
    try { $sac = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\CI\Policy' -Name VerifiedAndReputablePolicyState -ErrorAction Stop).VerifiedAndReputablePolicyState } catch { }
    $sacText = switch ($sac) { 1 { 'on' } 2 { 'in evaluation mode' } 0 { 'off' } default { 'not present' } }

    if ($Runtime -eq 'auto') {
        if ($sac -eq 1) {
            $Runtime = 'node'
            Say "Runtime: node (auto: Smart App Control is on, and it blocks relay.exe until releases are signed; node.exe is signed)."
        } else {
            $Runtime = 'rust'
            Say "Runtime: rust (auto: Smart App Control is $sacText, so relay.exe can run; it is the lightest)."
            if ($sac -eq 2) { Note "Smart App Control is in evaluation mode. If Windows turns it on later, relay.exe will be blocked: run this installer again then (auto picks node)." }
        }
    } elseif ($Runtime -eq 'rust' -and $sac -eq 1) {
        Fail ("Smart App Control is on: it blocks relay.exe, which is not signed yet. Install the node runtime instead " +
              "(-Runtime node, or `$env:RELAY_RUNTIME = 'node'), or wait for signed releases.")
    } else {
        Say "Runtime: $Runtime (chosen explicitly; Smart App Control is $sacText)."
    }

    # ---------- Node.js for the node runtime ----------
    $nodeExe = $null
    if ($Runtime -eq 'node') {
        $nodeExe = Find-Node $minNode
        if (-not $nodeExe) {
            if (Get-Command winget -ErrorAction SilentlyContinue) {
                Say "Node.js $minNode or newer not found: installing Node.js LTS with winget..."
                & winget install --id OpenJS.NodeJS.LTS -e --accept-source-agreements --accept-package-agreements
                $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
                $nodeExe = Find-Node $minNode
            }
            if (-not $nodeExe) {
                Fail ("the node runtime needs Node.js $minNode or newer. Install Node.js LTS (winget install --id OpenJS.NodeJS.LTS -e, " +
                      "or https://nodejs.org), open a new PowerShell window and run this installer again.")
            }
        }
        Say "Node.js: $nodeExe ($(& $nodeExe --version))"
    }

    $work = $null
    try {
        # ---------- the package ----------
        if ($From) {
            $src = [IO.Path]::GetFullPath($From)
            Say "Source: $src (local build)"
        } else {
            $work = Join-Path ([IO.Path]::GetTempPath()) ("relay-install-" + [guid]::NewGuid().ToString('N'))
            New-Item -ItemType Directory -Path $work | Out-Null
            $src = Get-RelayRelease -Repo $repo -Version $Version -Runtime $Runtime -Work $work
        }
        if ($Runtime -eq 'rust') {
            foreach ($f in 'relay.exe', 'relayw.exe') {
                if (-not (Test-Path -LiteralPath (Join-Path $src $f))) { Fail "$f is missing in $src (expected the rust package)." }
            }
        } else {
            foreach ($f in 'dist\relay.js', 'package.json', 'node_modules') {
                if (-not (Test-Path -LiteralPath (Join-Path $src $f))) { Fail "$f is missing in $src (expected the node package)." }
            }
        }

        # ---------- what is installed now ----------
        $previous = Get-InstalledRuntime -BinDir $binDir -NodeDir $nodeDir
        if ($previous) { Say "Installed now in ${dataDir}: $previous runtime." }

        # Stop the service of this data folder, so the new version (or runtime) is the one that runs.
        Stop-RelayService -DataDir $dataDir

        if ($previous -and $previous -ne $Runtime) {
            Say "Switching from $previous to $Runtime (config, keys, providers and the database are kept)."
            Remove-Runtime -Which $previous -BinDir $binDir -NodeDir $nodeDir -DataDir $dataDir
        }
        # Copies of relay.exe renamed away because they were running.
        Get-ChildItem -LiteralPath $binDir -Filter '*.exe.old-*' -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue

        # ---------- install ----------
        $flags = @()
        if ($NoAutostart) { $flags += '--no-autostart' }
        if ($NoClaude) { $flags += '--no-claude' }
        Say ""
        if ($Runtime -eq 'rust') {
            & (Join-Path $src 'relay.exe') install @flags
        } else {
            & $nodeExe (Join-Path $src 'dist\relay.js') install @flags
        }
        $code = $LASTEXITCODE

        # The service `relay install` started inherited this shell's handles (its output pipe, when a
        # tool or agent runs this script), and a caller waiting for that pipe to close would hang for
        # as long as Relay runs. Start it again the way autostart does, through ShellExecute, which
        # passes no handles on.
        Stop-RelayService -DataDir $dataDir -Quiet
        if ($code -ne 0) { Fail "``relay install`` failed (exit code $code): see the lines above." }
        Start-RelayService -Runtime $Runtime -DataDir $dataDir -NodeExe $nodeExe

        # ---------- check ----------
        if ($Runtime -eq 'rust' -and -not (Test-Path -LiteralPath $relayCmd)) {
            # Releases before 0.2.0 don't write it.
            [IO.File]::WriteAllText($relayCmd, "@`"%~dp0relay.exe`" %*`r`n")
        }
        if (-not (Test-Path -LiteralPath $relayCmd)) { Fail "$relayCmd was not written." }
        $v = (& $relayCmd --version | Out-String).Trim()
        $ok = $v -match "\($Runtime\)" -or ($Runtime -eq 'rust' -and $v -match '^relay \d+\.\d+\.\d+$')
        if (-not $ok) { Fail "$relayCmd --version says '$v', expected the $Runtime runtime." }
        Say ""
        Say "Installed $v."
        Say "Command: $relayCmd   (try: & `"$relayCmd`" key list)"
        if ($previous -and $previous -ne $Runtime) {
            if ($NoClaude) { Note "-NoClaude: a Claude Code entry the $previous runtime wrote was left as it is; run this installer again without -NoClaude to point it at $Runtime." }
            $creds = @(Get-ChildItem -LiteralPath (Join-Path $dataDir 'providers') -Filter '*.toml' -ErrorAction SilentlyContinue |
                Select-String -Pattern 'cred:([A-Za-z0-9_./:-]+)' -AllMatches | ForEach-Object { $_.Matches } | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
            if ($creds.Count -gt 0) {
                $where = if ($Runtime -eq 'node') { "$dataDir\secrets.json" } else { 'Windows Credential Manager' }
                Note "Secrets are kept per runtime ($Runtime reads them from $where). Store these again: $(($creds | ForEach-Object { "relay.cmd secret set $_" }) -join '; ')"
            }
        }
    } finally {
        if ($work) { Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue }
    }
}

# node.exe on PATH if it is at least $min, else $null.
function Find-Node([version]$min) {
    $cmd = Get-Command node -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $cmd) { return $null }
    try { $text = (& $cmd.Source --version | Out-String).Trim() } catch { return $null }
    if ($text -notmatch '^v(\d+)\.(\d+)') { return $null }
    if ([version]"$($Matches[1]).$($Matches[2])" -lt $min) {
        Write-Host "Node.js $text is older than $min."
        return $null
    }
    return $cmd.Source
}

# Download the runtime's zip and .sha256 from a release, check the hash, unpack. Returns the folder.
function Get-RelayRelease([string]$Repo, [string]$Version, [string]$Runtime, [string]$Work) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $headers = @{ 'User-Agent' = 'relay-install'; 'Accept' = 'application/vnd.github+json' }
    if ($Version) {
        $tag = if ($Version.StartsWith('v')) { $Version } else { "v$Version" }
        $api = "https://api.github.com/repos/$Repo/releases/tags/$tag"
    } else {
        $api = "https://api.github.com/repos/$Repo/releases/latest"
    }
    try { $rel = Invoke-RestMethod -Uri $api -Headers $headers -UseBasicParsing } catch { throw "Relay install stopped: can't read the release from $api ($($_.Exception.Message))." }
    $suffix = if ($Runtime -eq 'rust') { '-windows-x64.zip' } else { '-windows-node.zip' }
    $zip = $rel.assets | Where-Object { $_.name -like "relay-*$suffix" } | Select-Object -First 1
    if (-not $zip) { throw "Relay install stopped: release $($rel.tag_name) has no $Runtime package (relay-*$suffix). Pick the other runtime or a newer -Version." }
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

# 'rust', 'node' or $null: what bin\relay.cmd runs (or, before relay.cmd existed, what is there).
function Get-InstalledRuntime([string]$BinDir, [string]$NodeDir) {
    $cmd = Join-Path $BinDir 'relay.cmd'
    if (Test-Path -LiteralPath $cmd) {
        $text = Get-Content -LiteralPath $cmd -Raw
        if ($text -match 'relay\.js') { return 'node' }
        if ($text -match 'relay\.exe') { return 'rust' }
    }
    if (Test-Path -LiteralPath (Join-Path $BinDir 'relay.exe')) { return 'rust' }
    if (Test-Path -LiteralPath (Join-Path $NodeDir 'dist\relay.js')) { return 'node' }
    return $null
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

# Stop this data folder's service and its supervisor (both runtimes). Agent tasks run in their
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
function Start-RelayService([string]$Runtime, [string]$DataDir, [string]$NodeExe) {
    if ($Runtime -eq 'rust') {
        Start-Process -FilePath (Join-Path $DataDir 'bin\relayw.exe') -WorkingDirectory $DataDir
    } else {
        $script = Join-Path $DataDir 'node\dist\relay.js'
        Start-Process -FilePath 'conhost.exe' -ArgumentList @('--headless', "`"$NodeExe`"", "`"$script`"", 'relayw') -WorkingDirectory $DataDir -WindowStyle Hidden
    }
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

# Remove the other runtime's program files and its autostart entry; data stays.
function Remove-Runtime([string]$Which, [string]$BinDir, [string]$NodeDir, [string]$DataDir) {
    if ($Which -eq 'rust') {
        foreach ($f in 'relay.exe', 'relayw.exe') {
            $p = Join-Path $BinDir $f
            if (-not (Test-Path -LiteralPath $p)) { continue }
            try { Remove-Item -LiteralPath $p -Force }
            catch {
                # Still running (a stdio client): rename it away; the next install deletes it.
                Rename-Item -LiteralPath $p -NewName ("$f.old-" + [guid]::NewGuid().ToString('N').Substring(0, 8)) -ErrorAction SilentlyContinue
            }
        }
    } else {
        if (Test-Path -LiteralPath $NodeDir) { Remove-Item -LiteralPath $NodeDir -Recurse -Force -ErrorAction SilentlyContinue }
    }
    # The login entry, only if it starts this data folder's Relay.
    $runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $run = (Get-ItemProperty -Path $runKey -Name Relay -ErrorAction SilentlyContinue).Relay
    if ($run -and $run.IndexOf($DataDir + '\', [StringComparison]::OrdinalIgnoreCase) -ge 0) {
        Remove-ItemProperty -Path $runKey -Name Relay -ErrorAction SilentlyContinue
        Write-Host "Removed the $Which runtime's autostart entry."
    }
}

Install-Relay -Runtime $Runtime -Version $Version -From $From -NoAutostart:$NoAutostart.IsPresent -NoClaude:$NoClaude.IsPresent
