# Start an isolated interactive Editor review with copies of synthetic input files.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Gui,
    [Parameter(Mandatory)][ValidatePattern('^[a-z0-9-]{1,40}$')][string]$Brief,
    [string]$Inputs = (Join-Path $PSScriptRoot '..\.clipvault-local\qa\editor-inputs'),
    [switch]$Driver
)
$ErrorActionPreference = 'Stop'

function Get-OrdinaryReviewFileAttributes {
    param([string]$Path, [switch]$AllowMissing)

    try {
        $attributes = [IO.File]::GetAttributes($Path)
    } catch [IO.FileNotFoundException] {
        if ($AllowMissing) { return }
        throw
    }
    if ($attributes -band ([IO.FileAttributes]::Directory -bor [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected an ordinary review file: $Path"
    }
    $attributes
}

function New-ReviewHardLink {
    param([string]$Path, [string]$Target)

    # Windows PowerShell 5.1 treats brackets in New-Item hard-link targets as wildcards.
    $fsutil = Join-Path ([Environment]::SystemDirectory) 'fsutil.exe'
    $linkOutput = & $fsutil hardlink create $Path $Target 2>&1
    if ($LASTEXITCODE -ne 0) { throw "Windows hard-link creation failed: $linkOutput" }
}

function Initialize-ReviewExecutable {
    param([string]$Source, [string]$QaDirectory, [string]$RunDirectory)

    $store = Join-Path $QaDirectory 'editor-review-builds'
    if (!(Test-Path -LiteralPath $store)) { [void][IO.Directory]::CreateDirectory($store) }
    $dir = Get-Item -LiteralPath $store -Force
    if (!$dir.PSIsContainer -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected an ordinary review build directory: $store"
    }

    $destination = Join-Path $RunDirectory 'clipvault.exe'
    if ($null -ne (Get-OrdinaryReviewFileAttributes $destination -AllowMissing)) {
        throw "Review executable already exists: $destination"
    }

    [void](Get-OrdinaryReviewFileAttributes $Source)
    # Hash and copy from the same handle; Cargo can replace the source name.
    $sourceBytes = [IO.File]::Open($Source, 'Open', 'Read', ('Read, Delete'))
    try {
        $sha256 = [Security.Cryptography.SHA256]::Create()
        try {
            $buildHash = [BitConverter]::ToString($sha256.ComputeHash($sourceBytes)).Replace('-', '')
        } finally {
            $sha256.Dispose()
        }

        $cachedExe = Join-Path $store ($buildHash + '.exe')
        $lockPath = Join-Path $store ($buildHash + '.lock')
        $wait = [Diagnostics.Stopwatch]::StartNew()
        while ($true) {
            [void](Get-OrdinaryReviewFileAttributes $lockPath -AllowMissing)
            try {
                # Keep the lock file so all launchers lock the same file. The OS releases the handle on exit.
                $buildLock = [IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'None')
                break
            } catch [IO.IOException] {
                $errorCode = $_.Exception.GetBaseException().HResult -band 0xffff
                if ($errorCode -notin 32, 33 -or $wait.Elapsed.TotalSeconds -ge 30) { throw }
                Start-Sleep -Milliseconds 100
            }
        }

        try {
            $cachedAttributes = Get-OrdinaryReviewFileAttributes $cachedExe -AllowMissing
            if ($null -eq $cachedAttributes) {
                $stage = Join-Path $store ($buildHash + '-' + [guid]::NewGuid().ToString('N') + '.tmp')
                $stagedBytes = [IO.File]::Open($stage, 'CreateNew', 'Write', 'None')
                try {
                    try {
                        $sourceBytes.Position = 0
                        $sourceBytes.CopyTo($stagedBytes)
                    } finally {
                        $stagedBytes.Dispose()
                    }
                    if ((Get-FileHash -LiteralPath $stage -Algorithm SHA256).Hash -cne $buildHash) {
                        throw "Staged review executable does not match SHA-256 $buildHash"
                    }
                    [IO.File]::SetAttributes($stage, [IO.FileAttributes]::ReadOnly)
                    # The stage and published build are on the same volume. Move never overwrites a build.
                    [IO.File]::Move($stage, $cachedExe)
                } finally {
                    if ([IO.File]::Exists($stage)) { Remove-Item -LiteralPath $stage -Force }
                }
            } elseif (!($cachedAttributes -band [IO.FileAttributes]::ReadOnly) -or
                (Get-FileHash -LiteralPath $cachedExe -Algorithm SHA256).Hash -cne $buildHash) {
                throw "Review build cache has changed: $cachedExe"
            }
        } finally {
            $buildLock.Dispose()
        }
    } finally {
        $sourceBytes.Dispose()
    }

    try {
        New-ReviewHardLink -Path $destination -Target $cachedExe
    } catch {
        # Some filesystems and environments cannot create Windows hard links.
        # This copy never replaces an existing path.
        Write-Verbose "Using a private executable copy because the hard link failed: $($_.Exception.Message)"
        [IO.File]::Copy($cachedExe, $destination)
    }
    [void](Get-OrdinaryReviewFileAttributes $destination)
    if ((Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash -cne $buildHash) {
        throw "Review executable does not match SHA-256 $buildHash"
    }
    $buildHash
}

$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$localRoot = (Resolve-Path -LiteralPath (Join-Path $projectRoot '.clipvault-local')).Path
$exe = (Resolve-Path -LiteralPath $Gui).Path
$sourceDir = (Resolve-Path -LiteralPath $Inputs).Path
if (!$sourceDir.StartsWith($localRoot + '\',[StringComparison]::OrdinalIgnoreCase)) {
    throw 'Place the synthetic input files inside .clipvault-local in this project.'
}
$qa = Join-Path $localRoot 'qa'
$reviews = Join-Path $qa 'editor-reviews'
foreach ($dir in $projectRoot, $localRoot, $qa, $reviews) {
    if (!(Test-Path -LiteralPath $dir)) { [void][IO.Directory]::CreateDirectory($dir) }
    $item = Get-Item -LiteralPath $dir -Force
    if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected an ordinary review directory: $dir"
    }
}
$runName = $Brief + '-' + [guid]::NewGuid().ToString('N').Substring(0,8)
$run = Join-Path $reviews $runName
[void](New-Item -ItemType Directory -Path $run)
$runItem = Get-Item -LiteralPath $run -Force
if (!$runItem.PSIsContainer -or ($runItem.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw "Expected an ordinary review directory: $run"
}
$folders = @('inputs', 'output', 'profile', 'tmp')
if ($Driver) { $folders += 'driver' }
foreach ($folder in $folders) {
    [void][IO.Directory]::CreateDirectory((Join-Path $run $folder))
}
$inputFiles = @(Get-ChildItem -LiteralPath $sourceDir -File)
if (!$inputFiles.Count) { throw "No input files in $sourceDir" }
$hashes = foreach ($file in $inputFiles) {
    $copy = Join-Path (Join-Path $run 'inputs') $file.Name
    Copy-Item -LiteralPath $file.FullName -Destination $copy
    [pscustomobject]@{ name = $file.Name; sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $copy).Hash }
}
$hashes | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $run 'source-hashes.json') -Encoding utf8
$reviewExe = Join-Path $run 'clipvault.exe'
$buildHash = Initialize-ReviewExecutable -Source $exe -QaDirectory $qa -RunDirectory $run
$runtime = Join-Path (Split-Path -LiteralPath $exe) 'vcruntime140.dll'
if (Test-Path -LiteralPath $runtime) { Copy-Item -LiteralPath $runtime -Destination $run }
# Only the GUI is present here. Editor reviewers can work while the recording service is offline.
$psi = [Diagnostics.ProcessStartInfo]::new()
$psi.FileName = $reviewExe
$psi.WorkingDirectory = $run
$psi.UseShellExecute = $false
$psi.EnvironmentVariables['CLIPVAULT_DATA_DIR'] = Join-Path $run 'profile'
$psi.EnvironmentVariables['TEMP'] = Join-Path $run 'tmp'
$psi.EnvironmentVariables['TMP'] = $psi.EnvironmentVariables['TEMP']
$driverDir = $null
$psi.EnvironmentVariables.Remove('CLIPVAULT_EDITOR_REVIEW_DRIVER')
if ($Driver) {
    $driverDir = Join-Path $run 'driver'
    $psi.EnvironmentVariables['CLIPVAULT_EDITOR_REVIEW_DRIVER'] = $driverDir
}
foreach ($name in 'CLIPVAULT_RESIZE_CHECK','CLIPVAULT_INTERACTION_CHECK','CLIPVAULT_QA_CAPTURE_WINDOW','CLIPVAULT_SELFTEST') {
    $psi.EnvironmentVariables.Remove($name)
}
$process = [Diagnostics.Process]::Start($psi)
try {
    $identity = @{
        ProcessId = $process.Id
        BuildSHA256 = $buildHash
        StartedAtUtcTicks = $process.StartTime.ToUniversalTime().Ticks
    }
    $identity | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $run 'review-process.json') -Encoding utf8
    [pscustomobject]@{
        ProcessId = $identity.ProcessId
        BuildSHA256 = $buildHash
        Inputs = Join-Path $run 'inputs'
        Output = Join-Path $run 'output'
        Evidence = $run
        Driver = $driverDir
    }
} catch {
    if (!$process.HasExited) { $process.Kill() }
    throw
} finally {
    $process.Dispose()
}
