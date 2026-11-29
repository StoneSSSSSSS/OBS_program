<#
.SYNOPSIS
Closes one private ClipVault Editor review after its evidence is saved.
.EXAMPLE
.\scripts\stop-editor-review.ps1 -Run $review.Evidence -ProcessId $review.ProcessId -BuildSHA256 $review.BuildSHA256
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Run,
    [Parameter(Mandatory)][ValidateRange(1, [int]::MaxValue)][int]$ProcessId,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$BuildSHA256
)
$ErrorActionPreference = 'Stop'

$project = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$local = Join-Path $project '.clipvault-local'
$qa = Join-Path $local 'qa'
$reviews = Join-Path $qa 'editor-reviews'
$runPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Run)
$runPath = [IO.Path]::GetFullPath($runPath).TrimEnd('\','/')
if (![string]::Equals([IO.Path]::GetDirectoryName($runPath), $reviews, [StringComparison]::OrdinalIgnoreCase) -or
    [IO.Path]::GetFileName($runPath) -cnotmatch '^[a-z0-9-]{1,40}-[a-f0-9]{8}$') {
    throw 'Pass the Evidence path from this project''s start-editor-review.ps1.'
}
foreach ($dir in $project, $local, $qa, $reviews, $runPath) {
    $item = Get-Item -LiteralPath $dir -Force
    if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected an ordinary review directory: $dir"
    }
}

$exe = Join-Path $runPath 'clipvault.exe'
$receipt = Join-Path $runPath 'review-process.json'
# Runs created before the receipt was introduced still have the original input hash manifest.
$receiptItem = Get-Item -LiteralPath $receipt -Force -ErrorAction SilentlyContinue
$identity = if ($receiptItem) { $receipt } else { Join-Path $runPath 'source-hashes.json' }
foreach ($file in $exe, $identity) {
    $item = Get-Item -LiteralPath $file -Force
    if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected an ordinary review file: $file"
    }
}
if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -ine $BuildSHA256) {
    throw 'The private executable does not match the SHA-256 printed by the launcher.'
}

$startedAt = 0L
if ($receiptItem) {
    $recorded = Get-Content -LiteralPath $receipt -Raw | ConvertFrom-Json
    if ($recorded.ProcessId -ne $ProcessId -or $recorded.BuildSHA256 -ine $BuildSHA256 -or
        ![long]::TryParse($recorded.StartedAtUtcTicks, [ref]$startedAt) -or $startedAt -le 0) {
        throw 'The supplied process identity does not match the launch receipt.'
    }
}

try {
    $process = [Diagnostics.Process]::GetProcessById($ProcessId)
} catch [ArgumentException] {
    return 'Already stopped'
}
try {
    # Keep the process handle open through the identity checks and shutdown.
    [void]$process.Handle
    if ($process.HasExited) { return 'Already stopped' }
    if (!$exe.Equals($process.MainModule.FileName, [StringComparison]::OrdinalIgnoreCase) -or
        ($receiptItem -and $process.StartTime.ToUniversalTime().Ticks -ne $startedAt)) {
        throw 'The process ID does not identify this private review executable.'
    }

    # Give the GUI a chance to exit normally, then terminate only the verified process.
    if ($process.CloseMainWindow() -and $process.WaitForExit(3000)) { return 'Stopped' }
    if (!$process.HasExited) {
        try { $process.Kill() } catch {
            if (!$process.HasExited) { throw }
        }
    }
    if (!$process.WaitForExit(3000)) { throw 'The private review process did not exit.' }
    'Stopped'
} catch [InvalidOperationException], [ComponentModel.Win32Exception] {
    if ($process.HasExited) { return 'Already stopped' }
    throw
} finally {
    $process.Dispose()
}
