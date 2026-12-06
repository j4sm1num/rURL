# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 The rurl authors

<#
.SYNOPSIS
    Installs rurl on Windows from this source tree.

.DESCRIPTION
    Builds rurl with cargo (release, --locked) and installs rurl.exe into
    <Prefix>\bin, adding that directory to the user PATH. No administrator
    rights are needed for the default location.

    Nothing is downloaded unless -InstallRust is given.

.EXAMPLE
    .\install.ps1
.EXAMPLE
    .\install.ps1 -Prefix 'C:\Tools\rurl' -Yes
.EXAMPLE
    .\install.ps1 -Uninstall
#>
[CmdletBinding()]
param(
    # Installation root; the binary goes to <Prefix>\bin\rurl.exe.
    [string]$Prefix = (Join-Path $env:LOCALAPPDATA 'Programs\rurl'),
    # Remove an installed rurl and its PATH entry.
    [switch]$Uninstall,
    # Install the existing build from target\release (skip cargo build).
    [switch]$NoBuild,
    # Run 'cargo test' before installing (needs loopback networking).
    [switch]$RunTests,
    # Install the Rust toolchain with rustup if it is missing.
    [switch]$InstallRust,
    # Do not change the user PATH.
    [switch]$NoModifyPath,
    # Do not ask for confirmation.
    [switch]$Yes
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$Prog = 'rurl'
$MinRust = [version]'1.88.0'

function Write-Step([string]$Message) { Write-Host "rurl-install: $Message" }
function Write-Ok([string]$Message) { Write-Host "rurl-install: $Message" -ForegroundColor Green }
function Write-Warn([string]$Message) { Write-Host "rurl-install: warning: $Message" -ForegroundColor Yellow }
function Fail([string]$Message) {
    Write-Host "rurl-install: error: $Message" -ForegroundColor Red
    exit 1
}

function Confirm-Action([string]$Question) {
    if ($Yes) { return $true }
    if (-not [Environment]::UserInteractive -or [Console]::IsInputRedirected) {
        Fail "$Question - confirmation needed; re-run with -Yes"
    }
    $answer = Read-Host "rurl-install: $Question [y/N]"
    return $answer -match '^(y|yes)$'
}

function Test-Command([string]$Name) {
    return [bool](Get-Command $Name -ErrorAction SilentlyContinue)
}

function Test-RurlBinary([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $false }
    try {
        $out = & $Path --version 2>$null
        return ($LASTEXITCODE -eq 0) -and ("$out" -match "^$Prog ")
    } catch {
        return $false
    }
}

function Get-NormalizedPath([string]$Path) {
    # Resolve relative paths against the PowerShell location (not the process
    # working directory, which can differ).
    $full = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
    return [IO.Path]::GetFullPath($full).TrimEnd('\')
}

# ---- user PATH (registry, preserving REG_EXPAND_SZ) ---------------------------------

function Get-UserPathEntries {
    $key = Get-Item -LiteralPath 'HKCU:\Environment'
    $raw = $key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    return @("$raw".Split(';') | Where-Object { $_ -ne '' })
}

function Set-UserPathEntries([string[]]$Entries) {
    Set-ItemProperty -LiteralPath 'HKCU:\Environment' -Name 'Path' -Value ($Entries -join ';') -Type ExpandString
    # Setting any user variable broadcasts WM_SETTINGCHANGE, so new terminals
    # and Explorer pick up the change without logging out.
    [Environment]::SetEnvironmentVariable('RURL_INSTALL_REFRESH', '1', 'User')
    [Environment]::SetEnvironmentVariable('RURL_INSTALL_REFRESH', $null, 'User')
}

function Test-PathEntry([string[]]$Entries, [string]$Dir) {
    $want = Get-NormalizedPath $Dir
    foreach ($e in $Entries) {
        try {
            if ((Get-NormalizedPath ([Environment]::ExpandEnvironmentVariables($e))) -ieq $want) { return $true }
        } catch { }
    }
    return $false
}

function Add-ToUserPath([string]$Dir) {
    # @() keeps a one-element or empty result an array (functions unroll them).
    $entries = @(Get-UserPathEntries)
    if (Test-PathEntry $entries $Dir) { return $false }
    Set-UserPathEntries (@($entries) + $Dir)
    return $true
}

function Remove-FromUserPath([string]$Dir) {
    $want = Get-NormalizedPath $Dir
    $entries = @(Get-UserPathEntries)
    $kept = @($entries | Where-Object {
        try { (Get-NormalizedPath ([Environment]::ExpandEnvironmentVariables($_))) -ine $want } catch { $true }
    })
    if ($kept.Count -ne $entries.Count) {
        Set-UserPathEntries $kept
        return $true
    }
    return $false
}

# ---- checks ----------------------------------------------------------------------------

if ($PSVersionTable.PSEdition -eq 'Core' -and -not $IsWindows) {
    Fail 'this script is for Windows; on Linux, macOS and BSD run ./install.sh'
}

$SourceDir = $PSScriptRoot
$BinDir = Join-Path (Get-NormalizedPath $Prefix) 'bin'
$Target = Join-Path $BinDir "$Prog.exe"

# ---- uninstall -------------------------------------------------------------------------

if ($Uninstall) {
    if (-not (Test-Path -LiteralPath $Target)) {
        Write-Step "nothing to remove: $Target does not exist"
    } else {
        if (-not (Test-RurlBinary $Target)) { Fail "$Target does not look like rurl; refusing to remove it" }
        if (-not (Confirm-Action "remove ${Target}?")) { Fail 'aborted' }
        Remove-Item -LiteralPath $Target -Force
        Write-Ok "removed $Target"
        foreach ($dir in @($BinDir, (Split-Path $BinDir -Parent))) {
            if ((Test-Path -LiteralPath $dir) -and -not (Get-ChildItem -LiteralPath $dir -Force | Select-Object -First 1)) {
                Remove-Item -LiteralPath $dir -Force
            }
        }
    }
    if (Remove-FromUserPath $BinDir) { Write-Ok "removed $BinDir from the user PATH" }
    exit 0
}

$cargoToml = Join-Path $SourceDir 'Cargo.toml'
if (-not (Test-Path -LiteralPath $cargoToml) -or -not (Select-String -LiteralPath $cargoToml -Pattern '^name = "rurl"' -Quiet)) {
    Fail 'run this script from the rurl source tree (Cargo.toml not found next to it)'
}

$arch = $env:PROCESSOR_ARCHITECTURE
Write-Step "system: Windows $arch; installing to $Target"

function Install-Rust {
    if (-not (Confirm-Action 'Rust is not installed. Download and run the official rustup installer?')) {
        Fail 'aborted; install Rust from https://rustup.rs'
    }
    $rustupArch = if ($arch -eq 'ARM64') { 'aarch64' } else { 'x86_64' }
    $exe = Join-Path ([IO.Path]::GetTempPath()) "rustup-init-$PID.exe"
    $url = "https://static.rust-lang.org/rustup/dist/$rustupArch-pc-windows-msvc/rustup-init.exe"
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        Invoke-WebRequest -Uri $url -OutFile $exe -UseBasicParsing
        # Verify against the checksum published next to the installer.
        $expected = ("$((Invoke-WebRequest -Uri "$url.sha256" -UseBasicParsing).Content)".Trim() -split '\s+')[0]
        $actual = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
        if (-not $expected -or $actual -ine $expected) { Fail 'rustup-init.exe checksum mismatch; not running it' }
        & $exe -y --profile minimal
        if ($LASTEXITCODE -ne 0) { Fail 'rustup-init failed' }
    } finally {
        Remove-Item -LiteralPath $exe -Force -ErrorAction SilentlyContinue
    }
}

if (-not $NoBuild) {
    $cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
    if (-not (Test-Command 'cargo') -and (Test-Path -LiteralPath (Join-Path $cargoBin 'cargo.exe'))) {
        $env:Path = "$cargoBin;$env:Path"
    }
    if (-not (Test-Command 'cargo')) {
        if ($InstallRust) {
            Install-Rust
            $env:Path = "$cargoBin;$env:Path"
        } else {
            Fail 'cargo not found; install Rust from https://rustup.rs (winget install Rustlang.Rustup), or re-run with -InstallRust'
        }
    }

    $versionText = & rustc --version 2>$null
    if ("$versionText" -notmatch '^rustc (\d+)\.(\d+)\.(\d+)') { Fail "cannot determine the rustc version ($versionText)" }
    $rustVersion = [version]"$($Matches[1]).$($Matches[2]).$($Matches[3])"
    if ($rustVersion -lt $MinRust) {
        Fail "Rust $rustVersion is too old; rurl needs $MinRust or newer (run: rustup update stable)"
    }
    Write-Step "using Rust $rustVersion"

    # The MSVC toolchain needs the Visual C++ build tools (linker and C compiler
    # for the aws-lc crypto library).
    $hostTriple = ((& rustc -vV) | Select-String '^host: (.+)$').Matches[0].Groups[1].Value
    if ($hostTriple -like '*-msvc') {
        $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
        $hasVc = $false
        if (Test-Path -LiteralPath $vswhere) {
            $vc = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
            $hasVc = [bool]$vc
        }
        if (-not $hasVc -and -not (Test-Command 'cl.exe')) {
            Fail ('Visual C++ build tools not found. Install them with:' + [Environment]::NewLine +
                '  winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"')
        }
    }

    # aws-lc assembles its x86-64 code with NASM; without NASM the crate's
    # bundled, pre-assembled objects are used instead.
    if ($hostTriple -like 'x86_64-*' -and -not (Test-Command 'nasm')) {
        Write-Warn 'NASM not found; using the pre-assembled objects shipped with aws-lc-sys (install NASM with: winget install NASM.NASM)'
        $env:AWS_LC_SYS_PREBUILT_NASM = '1'
    }
    if ($hostTriple -like 'aarch64-*' -and -not (Test-Command 'clang-cl')) {
        Write-Warn 'clang-cl not found; the aws-lc build on ARM64 may need LLVM (winget install LLVM.LLVM)'
    }
}

# ---- build -------------------------------------------------------------------------------

$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $SourceDir 'target' }
if (-not [IO.Path]::IsPathRooted($targetDir)) { $targetDir = Join-Path $SourceDir $targetDir }
$Built = Join-Path $targetDir "release\$Prog.exe"

if (-not $NoBuild) {
    Push-Location -LiteralPath $SourceDir
    try {
        if ($RunTests) {
            Write-Step 'running the test suite (cargo test --locked)'
            & cargo test --locked
            if ($LASTEXITCODE -ne 0) { Fail 'tests failed' }
        }
        Write-Step 'building (cargo build --release --locked); the first build takes a few minutes'
        & cargo build --release --locked
        if ($LASTEXITCODE -ne 0) { Fail 'cargo build failed' }
    } finally {
        Pop-Location
    }
}

if (-not (Test-RurlBinary $Built)) { Fail "built binary not found or not working at $Built (run without -NoBuild)" }
$newVersion = "$(& $Built --version)"

# ---- install -------------------------------------------------------------------------------

if ((Test-Path -LiteralPath $Target) -and -not (Test-RurlBinary $Target)) {
    if (-not (Confirm-Action "$Target exists and is not rurl; replace it?")) { Fail 'aborted' }
}

New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
# Copy next to the target, then rename over it.
$tmp = Join-Path $BinDir ".$Prog.install.$PID.exe"
try {
    Copy-Item -LiteralPath $Built -Destination $tmp -Force
    try {
        Move-Item -LiteralPath $tmp -Destination $Target -Force
    } catch {
        Fail "cannot replace $Target (is rurl running?): $($_.Exception.Message)"
    }
} finally {
    if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue }
}

if (-not (Test-RurlBinary $Target)) { Fail "installation check failed: $Target does not run" }
Write-Ok "installed $newVersion to $Target"

# ---- PATH ------------------------------------------------------------------------------------

if ($NoModifyPath) {
    if (-not (Test-PathEntry @($env:Path.Split(';')) $BinDir)) {
        Write-Warn "$BinDir is not in PATH (left unchanged because of -NoModifyPath)"
    }
} else {
    if (Add-ToUserPath $BinDir) {
        Write-Ok "added $BinDir to the user PATH; open a new terminal to use 'rurl'"
    }
    if (-not (Test-PathEntry @($env:Path.Split(';')) $BinDir)) {
        $env:Path = "$BinDir;$env:Path"
    }
}

$found = Get-Command $Prog -ErrorAction SilentlyContinue | Select-Object -First 1
if ($found -and (Get-NormalizedPath $found.Source) -ine (Get-NormalizedPath $Target)) {
    Write-Warn "another rurl at $($found.Source) comes first in PATH"
}
