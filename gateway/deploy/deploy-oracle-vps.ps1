<#
.SYNOPSIS
Deploys `local-dictation-gateway` to the Oracle VPS without printing credentials.

.DESCRIPTION
- On a fresh installation, reads `OPENAI_API_KEY` and optional `GATEWAY_AUTH_TOKENS`
  from local `.env.local`, installs the systemd unit, and streams gateway.env over SSH stdin.
- When gateway.env already exists, preserves it and the installed systemd unit.
- Atomically replaces the prebuilt Linux binary and verifies `/healthz` after starting.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$RemoteHost,

    [string]$RemoteUser = "ubuntu",

    [Parameter(Mandatory = $true)]
    [string]$SshKeyPath,

    [string]$KnownHostsPath = "",

    [Parameter(Mandatory = $true)]
    [string]$BinaryPath,

    [string]$EnvLocalPath = "",

    [string]$BindAddr = "127.0.0.1:8787",

    [string]$OpenAiAsrModel = "gpt-transcribe",

    [string]$OpenAiCleanupModel = "gpt-6-luna"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if (-not $EnvLocalPath) {
    $EnvLocalPath = Join-Path $repoRoot ".env.local"
}

if (-not (Test-Path -LiteralPath $BinaryPath)) {
    throw "Prebuilt Linux gateway binary not found at: $BinaryPath"
}
if (-not (Test-Path -LiteralPath $SshKeyPath)) {
    throw "SSH private key not found at: $SshKeyPath"
}

function Read-DotEnvMap([string]$Path) {
    $map = @{}
    if (-not (Test-Path -LiteralPath $Path)) {
        return $map
    }
    foreach ($rawLine in [System.IO.File]::ReadAllLines($Path)) {
        $line = $rawLine.Trim()
        if (-not $line -or $line.StartsWith("#")) { continue }
        if ($line.StartsWith("export ")) {
            $line = $line.Substring(7).Trim()
        }
        $eq = $line.IndexOf('=')
        if ($eq -le 0) { continue }
        $key = $line.Substring(0, $eq).Trim()
        $val = $line.Substring($eq + 1).Trim()
        if ($val.Length -ge 2 -and (($val.StartsWith('"') -and $val.EndsWith('"')) -or ($val.StartsWith("'") -and $val.EndsWith("'")))) {
            $val = $val.Substring(1, $val.Length - 2)
        }
        if ($val) {
            $map[$key] = $val
        }
    }
    return $map
}

function New-RandomDeviceToken([string]$Prefix) {
    $bytes = New-Object byte[] 24
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    try {
        $rng.GetBytes($bytes)
        $hex = -join ($bytes | ForEach-Object { $_.ToString("x2") })
        return "${Prefix}_${hex}"
    } finally {
        $rng.Dispose()
        [Array]::Clear($bytes, 0, $bytes.Length)
    }
}

$sshCommon = @(
    "-i", $SshKeyPath,
    "-o", "BatchMode=yes",
    "-o", "IdentitiesOnly=yes",
    "-o", "ConnectTimeout=12"
)
if ($KnownHostsPath -and (Test-Path -LiteralPath $KnownHostsPath)) {
    $sshCommon += @("-o", "UserKnownHostsFile=$KnownHostsPath", "-o", "StrictHostKeyChecking=yes")
}

$target = "${RemoteUser}@${RemoteHost}"
$remoteEnv = "/etc/local-dictation-gateway/gateway.env"
& ssh @sshCommon $target "sudo -n sh -c 'test -e $remoteEnv || exit 2'"
$firstInstall = switch ($LASTEXITCODE) {
    0 { $false }
    2 { $true }
    default { throw "Could not determine whether remote gateway.env exists" }
}

Write-Output "Uploading prebuilt binary to $target ..."
& scp @sshCommon $BinaryPath "${target}:/tmp/local-dictation-gateway.new"
if ($LASTEXITCODE -ne 0) { throw "scp binary upload failed" }

if ($firstInstall) {
    $envMap = Read-DotEnvMap -Path $EnvLocalPath
    $openAiKey = $envMap["OPENAI_API_KEY"]
    if (-not $openAiKey) {
        throw "OPENAI_API_KEY is missing from $EnvLocalPath"
    }
    $gatewayTokens = $envMap["GATEWAY_AUTH_TOKENS"]
    if (-not $gatewayTokens) {
        $desktopTok = New-RandomDeviceToken -Prefix "qsgw_dsk"
        $laptopTok = New-RandomDeviceToken -Prefix "qsgw_lpt"
        $gatewayTokens = "desktop=$desktopTok,laptop=$laptopTok"
        $tokenReceiptDir = Join-Path $repoRoot "outputs\030-cloud-gateway"
        New-Item -ItemType Directory -Force -Path $tokenReceiptDir | Out-Null
        $tokenFile = Join-Path $tokenReceiptDir "gateway-device-tokens.local"
        [System.IO.File]::WriteAllText($tokenFile, "GATEWAY_AUTH_TOKENS=$gatewayTokens`nDESKTOP_TOKEN=$desktopTok`nLAPTOP_TOKEN=$laptopTok`n")
        $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        icacls $tokenFile /inheritance:r /grant:r ("*" + $sid + ":(R,W)") | Out-Null
    }

    Write-Output "Provisioning the gateway systemd unit and environment ..."
    $serviceFile = Join-Path $PSScriptRoot "local-dictation-gateway.service"
    & scp @sshCommon $serviceFile "${target}:/tmp/local-dictation-gateway.service.new"
    if ($LASTEXITCODE -ne 0) { throw "scp service upload failed" }
    & ssh @sshCommon $target "sudo install -m 0644 /tmp/local-dictation-gateway.service.new /etc/systemd/system/local-dictation-gateway.service && rm -f /tmp/local-dictation-gateway.service.new && sudo systemctl daemon-reload && sudo systemctl enable local-dictation-gateway.service"
    if ($LASTEXITCODE -ne 0) { throw "remote systemd provisioning failed" }

    $envContent = @(
        "GATEWAY_BIND_ADDR=$BindAddr",
        "GATEWAY_DB_PATH=/var/lib/local-dictation-gateway/gateway.db",
        "GATEWAY_AUTH_TOKENS=$gatewayTokens",
        "OPENAI_API_KEY=$openAiKey",
        "OPENAI_ASR_MODEL=$OpenAiAsrModel",
        "OPENAI_CLEANUP_MODEL=$OpenAiCleanupModel",
        "GATEWAY_MAX_AUDIO_BYTES=16777216",
        "GATEWAY_ASR_TIMEOUT_MS=20000",
        "GATEWAY_CLEANUP_TIMEOUT_MS=8000",
        "RUST_LOG=info"
    ) -join "`n"
    $stageEnv = @(
        'set -eu',
        'umask 077',
        ('stage=$(mktemp {0}.XXXXXX)' -f $remoteEnv),
        ('if cat > "$stage" && ln -- "$stage" {0}; then result=0; else result=1; fi' -f $remoteEnv),
        'rm -f -- "$stage"',
        'exit "$result"'
    ) -join '; '
    try {
        $envContent | & ssh @sshCommon $target "sudo install -d -m 0755 /etc/local-dictation-gateway && sudo sh -c '$stageEnv'"
        if ($LASTEXITCODE -ne 0) { throw "remote gateway.env installation failed" }
    } finally {
        $envContent = ""
        $openAiKey = ""
        $gatewayTokens = ""
    }
}

Write-Output "Installing the binary and restarting the gateway ..."
$installCmd = @(
    "set -eu",
    "sudo install -m 0755 /tmp/local-dictation-gateway.new /usr/local/bin/local-dictation-gateway.new",
    "sudo mv -f /usr/local/bin/local-dictation-gateway.new /usr/local/bin/local-dictation-gateway",
    "rm -f /tmp/local-dictation-gateway.new",
    "sudo systemctl restart local-dictation-gateway.service",
    "sleep 1",
    "sudo systemctl is-active local-dictation-gateway.service"
) -join "; "
& ssh @sshCommon $target $installCmd
if ($LASTEXITCODE -ne 0) { throw "systemd installation/start failed" }

Write-Output "Checking gateway health on loopback ..."
& ssh @sshCommon $target "curl -fsS http://$BindAddr/healthz && echo ''"
if ($LASTEXITCODE -ne 0) { throw "remote /healthz check failed" }

Write-Output "Deployment succeeded cleanly (zero secrets echoed)."
