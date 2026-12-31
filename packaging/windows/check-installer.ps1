# This installs and removes Rolling Pin. Use an isolated Windows test account.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Installer,
    [Parameter(Mandatory)][string]$Version,
    [string]$Image = "$PSScriptRoot\..\..\assets\icons\512x512\ing.ovenl.rolling_pin.png",
    [string]$Avif = "$PSScriptRoot\..\..\crates\rolling-pin\tests\fixtures\image-formats\alpha-10bit.avif",
    [string]$Identity = "$PSScriptRoot\..\browser\identity.json"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (![Environment]::Is64BitProcess -or $env:OS -ne 'Windows_NT') {
    throw 'Use 64-bit PowerShell on Windows.'
}

$Installer = (Resolve-Path -LiteralPath $Installer).ProviderPath
$Image = (Resolve-Path -LiteralPath $Image).ProviderPath
$Avif = (Resolve-Path -LiteralPath $Avif).ProviderPath
$browser = Get-Content -Raw -LiteralPath $Identity | ConvertFrom-Json
$local = [Environment]::GetFolderPath('LocalApplicationData')
$install = Join-Path $local 'Programs\Rolling Pin'
$data = Join-Path $local 'ing.ovenl.rolling_pin'
$cli = Join-Path $install 'rolling-pin.exe'
$daemon = Join-Path $install 'rolling-pind.exe'
$browserHost = Join-Path $install 'rolling-pin-browser-host.exe'
$uninstall = Join-Path $install 'Uninstall.exe'
$menu = Join-Path ([Environment]::GetFolderPath('Programs')) 'Rolling Pin'
$settingsLink = Join-Path ([Environment]::GetFolderPath('Programs')) 'Rolling Pin Settings.lnk'
$desktop = Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'Rolling Pin.lnk'
$config = Join-Path ([Environment]::GetFolderPath('ApplicationData')) 'ing.ovenl.rolling_pin'
$entry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\ing.ovenl.rolling_pin'
$firefox = "HKCU:\Software\Mozilla\NativeMessagingHosts\$($browser.host)"
$chrome = "HKCU:\Software\Google\Chrome\NativeMessagingHosts\$($browser.host)"
$chromium = "HKCU:\Software\Chromium\NativeMessagingHosts\$($browser.host)"
$firefoxManifest = Join-Path $data "NativeMessagingHosts\firefox\$($browser.host).json"
$chromeManifest = Join-Path $data "NativeMessagingHosts\chrome\$($browser.host).json"
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$runName = 'ing.ovenl.rolling_pin'
$startup = '"{0}" --background' -f $daemon
$session = (Get-Process -Id $PID).SessionId

function Get-Startup {
    if (Test-Path -LiteralPath $runKey) { (Get-Item -LiteralPath $runKey).GetValue($runName) }
}

function Wait-Until([scriptblock]$Condition, [string]$Failure) {
    $limit = [DateTime]::UtcNow.AddSeconds(30)
    do {
        if (& $Condition) { return }
        Start-Sleep -Milliseconds 200
    } while ([DateTime]::UtcNow -lt $limit)
    throw $Failure
}

function Get-PinProcess {
    Get-Process -Name 'rolling-pind' -ErrorAction SilentlyContinue |
        Where-Object { $_.SessionId -eq $session -and $_.Path -eq $daemon }
}

function Invoke-Binary([string]$File, [string]$Arguments, [int]$Expected = 0) {
    $info = [Diagnostics.ProcessStartInfo]::new($File, $Arguments)
    $info.UseShellExecute = $false
    $proc = [Diagnostics.Process]::Start($info)
    if (!$proc.WaitForExit(90000)) { throw "Timed out running $File $Arguments" }
    if ($proc.ExitCode -ne $Expected) {
        throw "$File $Arguments exited with $($proc.ExitCode), expected $Expected."
    }
}

function Test-BinaryVersion([string]$File) {
    $info = [Diagnostics.FileVersionInfo]::GetVersionInfo($File)
    $fixed = "$($info.FileMajorPart).$($info.FileMinorPart).$($info.FileBuildPart).$($info.FilePrivatePart)"
    if ($info.FileVersion -cne $Version -or $info.ProductVersion -cne $Version -or
        $fixed -ne "$Version.0" -or $info.ProductName -cne 'Rolling Pin') {
        throw "Unexpected version metadata in $File ($fixed, $($info.ProductVersion))."
    }
}

function Test-Registration([string]$Key, [string]$Path) {
    if ((Get-Item -LiteralPath $Key).GetValue('') -ne $Path) {
        throw "Wrong manifest path for $Key"
    }
    $manifest = Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
    if ($manifest.path -ne $browserHost -or $manifest.name -cne $browser.host -or $manifest.type -ne 'stdio') {
        throw "Wrong native host in $Path"
    }
    if ($Key -eq $firefox) {
        if (($manifest.allowed_extensions -join ',') -cne $browser.firefoxId) { throw 'Wrong Firefox ID.' }
    } elseif (($manifest.allowed_origins -join ',') -cne "chrome-extension://$($browser.chromeId)/") {
        throw 'Wrong Chrome ID.'
    }
}

function Test-Installation {
    foreach ($file in @($cli, $daemon, $browserHost)) { Test-BinaryVersion $file }
    $registration = Get-ItemProperty -LiteralPath $entry
    if ($registration.InstallLocation -ne $install -or $registration.DisplayVersion -ne $Version -or
        $registration.QuietUninstallString -ne ('"' + $uninstall + '" /S')) {
        throw 'Incorrect per-user installation registration.'
    }
    $notices = Join-Path $install 'THIRD-PARTY-NOTICES.txt'
    foreach ($file in @($uninstall, (Join-Path $install 'rolling_pin_app.dll'), (Join-Path $install 'LICENSE'), $notices)) {
        if ((Get-Item -LiteralPath $file).Length -eq 0) { throw "Empty file $file" }
    }
    foreach ($notice in @('libavif 1.', 'dav1d 1.')) {
        if (!(Select-String -LiteralPath $notices -SimpleMatch $notice -Quiet)) {
            throw "Missing decoder notice for $notice"
        }
    }
    $shell = New-Object -ComObject WScript.Shell
    if (Test-Path -LiteralPath $menu) { throw "Unexpected extra Start menu folder: $menu" }
    foreach ($path in @($desktop, $settingsLink)) {
        if (!(Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing shortcut $path" }
        $link = $shell.CreateShortcut($path)
        if ($link.TargetPath -ne $daemon -or $link.Arguments -ne '--settings') {
            throw "Wrong settings shortcut: $path"
        }
    }
    Test-Registration $firefox $firefoxManifest
    foreach ($key in @($chrome, $chromium)) {
        if ($browser.chromeId) {
            Test-Registration $key $chromeManifest
        } elseif (Test-Path -LiteralPath $key) {
            throw "Registered $key without a Chrome extension ID."
        }
    }
    if (Get-PinProcess) { throw 'Silent setup unexpectedly started Rolling Pin.' }
    Invoke-Binary $cli '--help'
}

function Test-Pin {
    $pin = & $cli $Image --json | Out-String | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or !$pin.pin_id) { throw 'Pinning a PNG failed.' }
    $status = & $cli status --json | Out-String | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or !$status.running -or $status.pin_count -ne 1 -or
        $status.views[0].renderer -notin @('cpu','dx12') -or
        $status.pins[0] -ne $pin.pin_id -or @(Get-PinProcess).Count -ne 1) {
        throw 'Wrong pin or process after loading a PNG.'
    }
}

function Test-Formats {
    $folder = Join-Path ([IO.Path]::GetTempPath()) ("Rolling Pin formats " + [Guid]::NewGuid().ToString('N'))
    $null = New-Item -Type Directory -Path $folder
    $text = Join-Path $folder 'text.svg'
    $embedded = Join-Path $folder 'embedded.svg'
    try {
        [IO.File]::WriteAllText($text, '<svg xmlns="http://www.w3.org/2000/svg" width="160" height="48"><text x="4" y="32" font-family="Arial" font-size="24">Rolling Pin</text></svg>')
        $encoded = [Convert]::ToBase64String([IO.File]::ReadAllBytes($Avif))
        [IO.File]::WriteAllText($embedded, ('<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48"><image width="64" height="48" href="data:image/avif;base64,' + $encoded + '"/></svg>'))
        foreach ($path in @($Avif, $text, $embedded)) {
            $pin = & $cli $path --json | Out-String | ConvertFrom-Json
            if ($LASTEXITCODE -ne 0 -or !$pin.pin_id) { throw "Cannot import $path" }
            $status = & $cli status --json | Out-String | ConvertFrom-Json
            $views = @($status.views | Where-Object { $_.id -eq $pin.pin_id })
            $width = if ($path -eq $text) { 160 } else { 64 }
            if ($LASTEXITCODE -ne 0 -or $views.Count -ne 1 -or
                $views[0].pixel_width -ne $width -or $views[0].pixel_height -ne 48) {
                throw "Unexpected pin dimensions for $path"
            }
            Invoke-Binary $cli ("close " + $pin.pin_id)
        }
        Write-Host '10-bit AVIF, SVG system text and embedded AVIF imports passed.'
    } finally {
        [IO.File]::Delete($text)
        [IO.File]::Delete($embedded)
        [IO.Directory]::Delete($folder)
    }
}

function Stop-TestDaemon {
    if (Get-PinProcess) {
        Invoke-Binary $cli 'quit'
        Wait-Until { !(Get-PinProcess) } 'The installed daemon did not exit.'
    }
}

Test-BinaryVersion $Installer
if ($null -ne (Get-Startup)) { throw "Use a clean account without a $runName startup entry." }
foreach ($path in @($install, $menu, $settingsLink, $desktop, $entry, $data, $config, $firefox, $chrome, $chromium)) {
    if (Test-Path -LiteralPath $path) { throw "Use a clean test account. Found $path" }
}
if ($env:LOCALAPPDATA -ne $local -or (Get-Process -Name 'rolling-pind' -ErrorAction SilentlyContinue |
    Where-Object { $_.SessionId -eq $session })) {
    throw 'Use a fresh Windows user session.'
}

$marker = Join-Path $data 'installer-check.txt'
try {
    Invoke-Binary $Installer '/S'
    Test-Installation
    if ((Get-Startup) -cne $startup) { throw 'Wrong sign-in command.' }
    Start-Process -FilePath $daemon -ArgumentList '--background'
    Wait-Until { @(Get-PinProcess).Count -eq 1 } 'Expected a background daemon at sign-in.'
    Wait-Until { & $cli status --json 2>$null | Out-Null; $LASTEXITCODE -eq 0 } 'The sign-in daemon did not become ready.'
    Stop-TestDaemon
    Set-Content -LiteralPath $marker -Value 'Keep user data' -Encoding ascii
    Test-Pin
    Test-Formats
    Invoke-Binary $Installer '/S' 2
    if (!(Get-PinProcess)) { throw 'Upgrade stopped an active daemon.' }
    Stop-TestDaemon
    Write-Host 'Install, shortcuts, browser registration, image pin and busy-file checks passed.'

    # Exercise the upgrade path with the tested installer and a stale version entry.
    Set-ItemProperty -LiteralPath $entry -Name DisplayVersion -Value '0.0.0'
    Invoke-Binary $Installer '/S'
    Test-Installation
    if ((Get-Startup) -cne $startup) { throw 'Upgrade changed sign-in startup.' }
    Remove-ItemProperty -LiteralPath $runKey -Name $runName
    Invoke-Binary $Installer '/S'
    if ((Get-Startup) -cne $startup) { throw 'Upgrade did not restore sign-in startup.' }
    Test-Pin
    Stop-TestDaemon
    if (!$browser.chromeId) {
        # A manually configured ID is local to this disposable user.
        $browser.chromeId = 'abcdefghijklmnopabcdefghijklmnop'
        Invoke-Binary $browserHost ("install --chrome-id " + $browser.chromeId)
        Test-Registration $chrome $chromeManifest
        Test-Registration $chromium $chromeManifest
    }
    Write-Host 'In-place reinstallation, pinning and Chrome registration passed.'

    Invoke-Binary $uninstall '/S'
    Wait-Until {
        !(Test-Path -LiteralPath $install) -and !(Test-Path -LiteralPath $entry)
    } 'Uninstaller did not finish.'
    if ($null -ne (Get-Startup)) { throw 'Uninstaller left a sign-in command.' }
    foreach ($path in @($menu, $settingsLink, $desktop, $firefox, $chrome, $chromium, $firefoxManifest, $chromeManifest)) {
        if (Test-Path -LiteralPath $path) { throw "Uninstaller left $path" }
    }
    if ((Get-Content -LiteralPath $marker) -ne 'Keep user data') { throw 'User data changed.' }
    Write-Host "Rolling Pin $Version uninstalled. User data preserved."
} finally {
    Stop-TestDaemon
    if (Test-Path -LiteralPath $uninstall) { Invoke-Binary $uninstall '/S' }
    if (Test-Path -LiteralPath $marker) { Remove-Item -LiteralPath $marker }
}
