# LOCAL DEMO, not an installer: `.\scripts\sitelink-demo.ps1`
# Starts the Site Link hub, a gateway, and an agent on loopback, sends GET /api/health through
# the tunnel, and keeps all three running until Ctrl+C. See docs/SITE_LINK_DEPLOY.md.
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')
. (Join-Path $PSScriptRoot 'env.ps1')
cargo build -p unified-vms-sitelink -p unified-vms-gateway
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

$token = [guid]::NewGuid().ToString('N')
$site = [guid]::NewGuid().ToString()
$data = Join-Path ([IO.Path]::GetTempPath()) "sitelink-demo-$site"
$hubData = "$data-hub"
$hubOut = "$data-hub.out"
$fingerprint = $null

function Wait-Port([int]$port) {
    for ($i = 0; $i -lt 100; $i++) {
        try {
            [Net.Sockets.TcpClient]::new('127.0.0.1', $port).Dispose()
            return
        } catch {
            Start-Sleep -Milliseconds 200
        }
    }
    throw "nothing listens on 127.0.0.1:$port"
}

function Write-Ascii($stream, [string]$text) {
    $bytes = [Text.Encoding]::ASCII.GetBytes($text)
    $stream.Write($bytes, 0, $bytes.Length)
}

# The fingerprint=HEX line the hub prints once it listens.
function Wait-Fingerprint {
    for ($i = 0; $i -lt 100; $i++) {
        $line = Get-Content $hubOut -ErrorAction SilentlyContinue | Where-Object { $_ -like 'fingerprint=*' }
        if ($line) {
            return $line.Substring('fingerprint='.Length)
        }
        Start-Sleep -Milliseconds 200
    }
    throw 'the hub printed no fingerprint'
}

# Trusts only the hub certificate whose SHA-256 is the fingerprint the hub printed.
$pinned = [Net.Security.RemoteCertificateValidationCallback] {
    param($sender, $certificate, $chain, $errors)
    $digest = [Security.Cryptography.SHA256]::Create().ComputeHash($certificate.GetRawCertData())
    (-join ($digest | ForEach-Object { $_.ToString('x2') })) -eq $script:fingerprint
}

# Sends one request line to the hub's center listener over TLS and returns the detail of its
# OK. With $http, sends $http on the same connection after the OK and returns the reply.
function Invoke-Hub([string]$line, [string]$http) {
    $client = [Net.Sockets.TcpClient]::new('127.0.0.1', 7701)
    try {
        $stream = [Net.Security.SslStream]::new($client.GetStream(), $false, $pinned)
        $stream.AuthenticateAsClient('sitelink-hub', $null, [Security.Authentication.SslProtocols]::Tls12, $false)
        $stream.ReadTimeout = 20000
        $reader = [IO.StreamReader]::new($stream, [Text.Encoding]::ASCII)
        Write-Ascii $stream "$line`n"
        $reply = $reader.ReadLine()
        if ($reply -notlike 'OK*') {
            throw "the hub answered '$reply'"
        }
        if (-not $http) {
            return $reply.Substring(2).Trim()
        }
        Write-Ascii $stream $http
        return $reader.ReadToEnd()
    } finally {
        $client.Dispose()
    }
}

$procs = @()
try {
    $env:SITELINK_OWNER_TOKEN = $token
    $procs += Start-Process 'target\debug\sitelink-hub.exe' -NoNewWindow -PassThru `
        -ArgumentList '--data-dir', "`"$hubData`"" -RedirectStandardOutput $hubOut
    Remove-Item Env:SITELINK_OWNER_TOKEN
    $procs += Start-Process 'target\debug\unified-vms-gateway.exe' -NoNewWindow -PassThru `
        -ArgumentList '--site-link-listen', '127.0.0.1:8081', '--data-dir', "`"$data`"", '--ephemeral-secrets'
    $fingerprint = Wait-Fingerprint
    Wait-Port 8081

    Write-Host "Hub fingerprint: $fingerprint"
    $code = Invoke-Hub "MINT $token $site 600"
    Write-Host "Pairing code: $code"
    $env:SITELINK_CODE = $code
    $procs += Start-Process 'target\debug\sitelink-agent.exe' -NoNewWindow -PassThru `
        -ArgumentList '--hub', '127.0.0.1:7700', '--hub-fingerprint', $fingerprint, '--gateway', '127.0.0.1:8081'
    Remove-Item Env:SITELINK_CODE
    for ($i = 0; (Invoke-Hub "STATUS $token $site") -ne 'online'; $i++) {
        if ($i -ge 100) {
            throw 'the agent did not come online'
        }
        Start-Sleep -Milliseconds 200
    }

    Write-Host 'GET /api/health through the tunnel answered:'
    Write-Host (Invoke-Hub "SITE $token $site" "GET /api/health HTTP/1.1`r`nHost: shop`r`nConnection: close`r`n`r`n")
    Write-Host 'Hub, gateway and agent are running. Press Ctrl+C to stop them.'
    while ($true) {
        Start-Sleep -Seconds 1
    }
} finally {
    $procs | Stop-Process -Force -ErrorAction SilentlyContinue
    # The gateway holds its database files until it has exited.
    $procs | Wait-Process -Timeout 10 -ErrorAction SilentlyContinue
    Remove-Item -Recurse -Force $data, $hubData, $hubOut -ErrorAction SilentlyContinue
}
