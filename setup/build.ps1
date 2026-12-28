<#
  Builds setup\out\RelaySetup.exe: one file that installs, updates and removes Relay.
  -From <folder>   use the relay.exe and relayw.exe there (a release's) instead of building them
  -Test            for test.py only: the registry and the Start menu go to a test place
#>
param([string]$From = '', [switch]$Test)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot; $repo = Split-Path $here
$version = (Select-String -Path "$repo\Cargo.toml" -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$store = (Get-Content -Raw "$repo\store\store.json" | ConvertFrom-Json).windows.version
if ($store -ne $version) { throw "store\store.json has version $store, Cargo.toml says $version" }

function Build([string]$Folder, [string[]]$More) {
    # Paths of this PC would otherwise be in the program, with the user's name in them.
    $env:CARGO_ENCODED_RUSTFLAGS = (@("$env:USERPROFILE=home", "$env:USERPROFILE\.cargo=cargo", "$repo=relay") | ForEach-Object { "--remap-path-prefix=$_" }) + '-Ctarget-feature=+crt-static' -join [char]0x1f
    $env:CFLAGS = "/d1trimfile:$env:USERPROFILE\" # the same for the C code in it
    Push-Location $Folder
    try { cmd /d /c "cargo build --release --locked $More 2>&1"; if ($LASTEXITCODE) { throw "cargo build failed in $Folder" } } finally { Pop-Location; $env:CARGO_ENCODED_RUSTFLAGS = $null; $env:CFLAGS = $null }
}

if (-not $From) { Build $repo @('--bin', 'relay', '--bin', 'relayw'); $From = "$repo\target\release" }
$target = if ($Test) { "$here\target\test" } else { "$here\target" }
Build $here $(if ($Test) { @('--features', 'test', '--target-dir', "`"$target`"") } else { @() })
$own = "$target\release"

foreach ($f in "$From\relay.exe", "$From\relayw.exe", "$own\Relay.exe", "$own\RelaySetup.exe") {
    if (-not (Test-Path -LiteralPath $f)) { throw "$f is missing" }
    $v = (Get-Item -LiteralPath $f).VersionInfo.FileVersion
    if ($v -ne $version) { throw "$f has version $v, Cargo.toml says $version" }
    if ([Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($f)) -match 'VCRUNTIME140') { throw "$f needs VCRUNTIME140.dll, which a fresh Windows doesn't have" }
}

# What src/main.rs unpacks: each program with its name and length, together in one gzip, behind RelaySetup.exe.
$packed = New-Object IO.MemoryStream
$zip = New-Object IO.Compression.GZipStream($packed, [IO.Compression.CompressionLevel]::Optimal, $true)
foreach ($p in @(@('relay.exe', "$From\relay.exe"), @('relayw.exe', "$From\relayw.exe"), @('opens.exe', "$own\Relay.exe"))) {
    $name = [Text.Encoding]::ASCII.GetBytes($p[0]); $body = [IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $p[1]).Path)
    $zip.WriteByte($name.Length); $zip.Write($name, 0, $name.Length); $zip.Write([BitConverter]::GetBytes([int64]$body.Length), 0, 8); $zip.Write($body, 0, $body.Length)
}
$zip.Dispose()
$out = if ($Test) { "$here\out\test" } else { "$here\out" }
New-Item -ItemType Directory -Force $out | Out-Null
$f = [IO.File]::Create("$out\RelaySetup.exe")
try {
    $exe = [IO.File]::ReadAllBytes("$own\RelaySetup.exe"); $f.Write($exe, 0, $exe.Length)
    $packed.WriteTo($f); $f.Write([BitConverter]::GetBytes([int64]$packed.Length), 0, 8)
    $f.Write([Text.Encoding]::ASCII.GetBytes('RELAY-PROGRAMS-1'), 0, 16)
} finally { $f.Dispose() }
"$out\RelaySetup.exe  $version  $([math]::Round((Get-Item "$out\RelaySetup.exe").Length / 1MB, 1)) MB"
