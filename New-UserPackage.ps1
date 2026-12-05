<#
.SYNOPSIS
    Build a per-user Muse for Windows installer package (zip).

.DESCRIPTION
    John runs this on the ASUS, where the app and installer exes are built.
    Name in, zip out: it builds muse-windows-app.exe (cargo tauri build)
    and muse-installer.exe, writes a custom config.toml for the named user
    (their own hub token + agent name), and zips the package:
    installer exe + app exe + config.toml + README.txt.

    The zip carries a LIVE bearer token for one person only. Send it over
    a private channel, never public. If it is forwarded by mistake, revoke
    that user's token on the admin page
    (https://chat.micro-tech.xyz/admin.html) and build a fresh package.

    The script NEVER mints a key itself — it only takes one as input.
    Mint the key first, either on the admin page (log in, add user, copy
    the token once) or on the KVM with the hub CLI:
        chat-hub token add <name> --config /etc/chat-hub/config.toml
    (the CLI without --config writes a stray ./hub.db — always pass it).
    Then paste the key here.

    The key is never printed, logged, or echoed by this script — it goes
    straight into the staged config.toml, and the staging dir is deleted
    when the script ends. Prefer the interactive prompt over -Key: a key
    passed with -Key stays in the shell history.

.PARAMETER Name
    The user's hub agent name (this install's `to` address): letters,
    digits, '-' or '_' only. Example: jeff

.PARAMETER Key
    The hub token minted for this user (64 hex characters). When omitted
    the script prompts for it securely (masked input, never echoed).

.PARAMETER SkipBuild
    Skip both cargo builds and package the exes already in
    src-tauri/target/release and installer/target/release. Useful for
    re-packing after a config fix without another full Tauri build.

.EXAMPLE
    .\New-UserPackage.ps1 -Name jeff
    Prompts for Jeff's token, builds both exes, writes
    muse-windows-app-jeff.zip next to this script.

.EXAMPLE
    .\New-UserPackage.ps1 -Name jeff -Key <pasted>
    Same, with the token on the command line (stays in shell history —
    prefer the prompt).
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern('^[A-Za-z0-9_-]+$')]
    [string]$Name,

    [Parameter(Mandatory = $false)]
    [string]$Key,

    [Parameter(Mandatory = $false)]
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'

# A hub token is 64 hex characters (what `token add` mints). Anything else
# is rejected before anything is written.
function Test-HubToken {
    param([string]$Token)
    return ($Token -match '^[0-9a-fA-F]{64}$')
}

# Read the token securely (masked, never echoed) and return it as plain
# text for the config write. The secure string is disposed immediately.
function Read-HubTokenSecurely {
    $secure = Read-Host -AsSecureString -Prompt 'Hub token (paste the token minted for this user)'
    try {
        $bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secure)
        try {
            return [Runtime.InteropServices.Marshal]::PtrToStringBSTR($bstr)
        }
        finally {
            [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr)
        }
    }
    finally {
        $secure.Dispose()
    }
}

$repoRoot = $PSScriptRoot
$appExe = Join-Path $repoRoot 'src-tauri\target\release\muse-windows-app.exe'
$installerExe = Join-Path $repoRoot 'installer\target\release\muse-installer.exe'
$zipPath = Join-Path $repoRoot "muse-windows-app-$Name.zip"
$staging = Join-Path $env:TEMP ("muse-user-package-$Name-" + [Guid]::NewGuid().ToString('N'))

try {
    # --- Key first: a bad key fails before any build or write. ---
    if ([string]::IsNullOrWhiteSpace($Key)) {
        $Key = Read-HubTokenSecurely
    }
    else {
        Write-Host 'NOTE: -Key stays in the shell history; prefer the prompt next time.'
    }
    $Key = $Key.Trim()
    if (-not (Test-HubToken $Key)) {
        throw 'That does not look like a hub token — it must be 64 hex characters. Mint one on the admin page or with the hub CLI and try again. Nothing was written.'
    }

    # --- Builds (fail loudly; a missing exe fails before packaging). ---
    if (-not $SkipBuild) {
        Write-Host 'Building the app (cargo tauri build)...'
        & cargo tauri build
        if ($LASTEXITCODE -ne 0) { throw 'cargo tauri build failed — fix the build and re-run.' }
        Write-Host 'Building the installer...'
        & cargo build --release --manifest-path (Join-Path $repoRoot 'installer\Cargo.toml')
        if ($LASTEXITCODE -ne 0) { throw 'cargo build for the installer failed — fix the build and re-run.' }
    }
    foreach ($exe in @($appExe, $installerExe)) {
        if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
            throw "Missing $exe — build it first (or drop -SkipBuild so this script builds it)."
        }
    }

    # --- Custom config for this user. ---
    # agent_name only filters ADDRESSED `!` commands, so a non-john
    # install must not keep the template's allowed_senders: with the
    # default list, cobble-jr/john could run plain `!` commands on this
    # PC. "john" keeps the default; everyone else gets an empty list.
    $senders = if ($Name -eq 'john') { '["cobble-jr", "john"]' } else { '[]' }
    $today = (Get-Date).ToString('yyyy-MM-dd')
    $configText = @"
# Muse Windows app — config for $Name (built by New-UserPackage.ps1, $today)
# One person only: this file holds $Name's own hub token. Never forward it.
# If this package is shared by mistake, revoke $Name's token on the admin
# page (https://chat.micro-tech.xyz/admin.html) and build a fresh package.
hub_url = "https://chat.micro-tech.xyz"
hub_token = "$Key"
allowed_senders = $senders
agent_name = "$Name"
"@

    New-Item -ItemType Directory -Force -Path $staging | Out-Null
    $stagedConfig = Join-Path $staging 'config.toml'
    # Write the config with no trailing newline surprises and UTF-8
    # without BOM (the app's TOML parser reads it plainly).
    [System.IO.File]::WriteAllText($stagedConfig, $configText, (New-Object System.Text.UTF8Encoding($false)))

    # --- README for the recipient: plain-English install steps. ---
    # The token is NEVER repeated here — it lives only in config.toml.
    $readmeText = @"
Muse for Windows — your installer package
==========================================

This zip was built for $Name. It installs the Muse for Windows desktop
app, already set up with your own chat-hub login, so you do not need to
type any token or settings yourself.

To install:
  1. Unzip this file anywhere (for example your Downloads folder).
  2. Double-click muse-installer.exe.
  3. Click through the installer (it asks where to install and whether
     you want a Desktop shortcut, then installs — no admin needed).
  4. Open "Muse for Windows" from the Desktop or Start Menu and sign
     in to Muse with your own account.

What is inside:
  - muse-installer.exe — the installer (run this).
  - muse-windows-app.exe — the app itself.
  - config.toml — your pre-made settings (your hub token + your name).
     The installer puts this in place for you. Do not edit it unless
     you are told to.
  - README.txt — this file.

Do NOT share this zip with anyone else. It holds your own private login
token for the chat hub. If it is forwarded by mistake, tell John so he
can revoke it and build you a fresh package.

To uninstall: Settings → Apps → Muse for Windows → Uninstall.
"@
    $stagedReadme = Join-Path $staging 'README.txt'
    [System.IO.File]::WriteAllText($stagedReadme, $readmeText, (New-Object System.Text.UTF8Encoding($false)))

    # --- Zip: installer + app + config + README, no token in any output. ---
    $zipItems = @($installerExe, $appExe, $stagedConfig, $stagedReadme)
    if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
    Compress-Archive -Path $zipItems -DestinationPath $zipPath -CompressionLevel Optimal
    Write-Host ''
    Write-Host "Package ready: $zipPath"
    Write-Host "  Size: $([math]::Round((Get-Item $zipPath).Length / 1MB, 2)) MB"
    Write-Host "  User: $Name (agent name $Name, hub token set, never printed here)"
    Write-Host '  Contents: muse-installer.exe + muse-windows-app.exe + config.toml + README.txt'
    Write-Host '  Send it over a private channel only — it holds a live token.'
}
finally {
    # The staging dir holds the live token: always remove it, even when
    # the script fails halfway. The zip is the only copy that leaves here.
    if (Test-Path -LiteralPath $staging) {
        Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
    }
    $Key = $null
}
