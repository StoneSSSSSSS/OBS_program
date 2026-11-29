# Publish the current Windows release beside the project's README.
[CmdletBinding()]
param(
    [string]$Binaries = (Join-Path $PSScriptRoot '..\target\release'),
    [string]$RuntimeDll = (Join-Path $env:SystemRoot 'System32\vcruntime140.dll')
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$local = Join-Path $root '.clipvault-local'
$app = Join-Path $root 'ClipVault'
$assets = Join-Path $app 'assets'

function Assert-OrdinaryDirectory([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if (!$item) { [void][IO.Directory]::CreateDirectory($Path); return }
    if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected an ordinary directory at $Path."
    }
}

function Assert-X64Binary([string]$Path) {
    $file = [IO.File]::OpenRead($Path)
    $reader = [IO.BinaryReader]::new($file)
    try {
        if ($reader.ReadUInt16() -ne 0x5a4d) { throw "Invalid Windows binary: $Path" }
        $file.Position = 0x3c
        $file.Position = $reader.ReadUInt32()
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw "Expected a 64-bit x86 Windows binary: $Path"
        }
    } finally { $reader.Dispose() }
}

$bin = (Resolve-Path -LiteralPath $Binaries).Path
$runtime = (Resolve-Path -LiteralPath $RuntimeDll).Path
$inputs = [ordered]@{
    'ClipVault.exe' = Join-Path $bin 'clipvault.exe'
    'clipvault-service.exe' = Join-Path $bin 'clipvault-service.exe'
    'vcruntime140.dll' = $runtime
}
foreach ($path in $inputs.Values) { Assert-X64Binary $path }
$signature = Get-AuthenticodeSignature -LiteralPath $runtime
if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation(,|$)') {
    throw 'Choose the signed Microsoft x64 vcruntime140.dll.'
}
foreach ($image in 'icon_256.png','overlay_img.png','tray_idle.png','tray_rec.png','tray_warn.png') {
    $inputs["assets\$image"] = (Resolve-Path -LiteralPath (Join-Path $root "assets\$image")).Path
}

Assert-OrdinaryDirectory $local
$lock = [IO.File]::Open((Join-Path $local 'portable-release.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
$stage = Join-Path $local ('portable-stage-' + [guid]::NewGuid().ToString('N'))
$rollbackFailed = $false
try {
    Assert-OrdinaryDirectory $app
    Assert-OrdinaryDirectory $assets
    $payload = Join-Path $stage 'app'
    [void][IO.Directory]::CreateDirectory((Join-Path $payload 'assets'))
    $moves = [ordered]@{}
    foreach ($relative in $inputs.Keys) {
        $staged = Join-Path $payload $relative
        [IO.File]::Copy($inputs[$relative], $staged)
        $moves[(Join-Path $app $relative)] = $staged
    }

    $zip = Join-Path $stage 'ClipVault-Windows-x64.zip'
    [IO.Compression.ZipFile]::CreateFromDirectory($payload, $zip, [IO.Compression.CompressionLevel]::Optimal, $true)
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $entries = @($archive.Entries | Where-Object Name)
        if ($entries.Count -ne $inputs.Count) { throw 'The archive is missing a package member.' }
        foreach ($entry in $entries) {
            $relative = $entry.FullName.Replace('/','\')
            if (!$relative.StartsWith('app\') -or !$inputs.Contains($relative.Substring(4))) {
                throw "Unexpected archive member: $relative"
            }
            $stream = $entry.Open()
            try { $packed = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash } finally { $stream.Dispose() }
            if ($packed -ne (Get-FileHash -LiteralPath $inputs[$relative.Substring(4)]).Hash) {
                throw "Content mismatch in $relative"
            }
        }
    } finally { $archive.Dispose() }
    $moves[(Join-Path $local 'ClipVault-Windows-x64.zip')] = $zip

    $shortcutFile = Join-Path $stage 'Open ClipVault.lnk'
    $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcutFile)
    $shortcut.TargetPath = Join-Path $app 'ClipVault.exe'
    $shortcut.WorkingDirectory = $app
    $shortcut.IconLocation = $shortcut.TargetPath + ',0'
    $shortcut.Description = 'Open ClipVault'
    $shortcut.Save()
    $moves[(Join-Path $root 'Open ClipVault.lnk')] = $shortcutFile

    $committed = [Collections.Generic.List[object]]::new()
    try {
        foreach ($destination in $moves.Keys) {
            $incoming = $moves[$destination]
            $backup = $null
            $existing = Get-Item -LiteralPath $destination -Force -ErrorAction SilentlyContinue
            if ($existing) {
                if ($existing.PSIsContainer -or ($existing.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                    throw "Expected an ordinary package file at $destination."
                }
                if ((Get-FileHash -LiteralPath $incoming).Hash -eq (Get-FileHash -LiteralPath $destination).Hash) { continue }
                $backup = Join-Path $stage ('previous-' + $committed.Count)
                [IO.File]::Replace($incoming, $destination, $backup)
            } else {
                [IO.File]::Move($incoming, $destination)
            }
            $committed.Add([pscustomobject]@{ Destination = $destination; Backup = $backup })
        }
    } catch {
        $failure = $_
        for ($i = $committed.Count - 1; $i -ge 0; $i--) {
            $change = $committed[$i]
            try {
                if ($change.Backup) {
                    [IO.File]::Replace($change.Backup, $change.Destination, (Join-Path $stage "undone-$i"))
                } else {
                    [IO.File]::Move($change.Destination, (Join-Path $stage "undone-$i"))
                }
            } catch { $rollbackFailed = $true }
        }
        if ($rollbackFailed) { throw "Package update interrupted. Previous files are in $stage. $failure" }
        throw $failure
    }
    Write-Output (Join-Path $app 'ClipVault.exe')
    Write-Output (Join-Path $local 'ClipVault-Windows-x64.zip')
} finally {
    try {
        if (!$rollbackFailed -and [IO.Directory]::Exists($stage)) {
            $stagedPath = (Resolve-Path -LiteralPath $stage).Path
            $stageItem = Get-Item -LiteralPath $stagedPath -Force
            if ([IO.Path]::GetDirectoryName($stagedPath) -eq $local -and
                $stageItem.Name -match '^portable-stage-[0-9a-f]{32}$' -and
                !($stageItem.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                Remove-Item -LiteralPath $stagedPath -Recurse -Force
            }
        }
    } finally { $lock.Dispose() }
}
