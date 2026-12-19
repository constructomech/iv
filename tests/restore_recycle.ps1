# Used only by ignored native deletion tests on an ephemeral Windows CI runner.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$OriginalPath)

$ErrorActionPreference = "Stop"
# Rust canonicalization expands 8.3 aliases and adds an extended prefix.
# Explorer's Recycle Bin properties use the ordinary long path.
if ($OriginalPath.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
    $OriginalPath = '\\' + $OriginalPath.Substring(8)
} elseif ($OriginalPath.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase)) {
    $OriginalPath = $OriginalPath.Substring(4)
}
$parent = [System.IO.Path]::GetDirectoryName($OriginalPath)
$name = [System.IO.Path]::GetFileName($OriginalPath)
$stem = [System.IO.Path]::GetFileNameWithoutExtension($OriginalPath)
$shell = New-Object -ComObject Shell.Application
$bin = $shell.NameSpace(10)
if ($null -eq $bin) { throw "Cannot enumerate the Recycle Bin" }

$found = $false
foreach ($item in $bin.Items()) {
    $deletedFrom = $item.ExtendedProperty("System.Recycle.DeletedFrom")
    if ($deletedFrom -eq $parent -and ($item.Name -eq $name -or $item.Name -eq $stem)) {
        $item.InvokeVerb("undelete")
        $found = $true
        break
    }
}
if (-not $found) { throw "The disposable fixture is not recoverable from the Recycle Bin: $OriginalPath" }

$deadline = [DateTime]::UtcNow.AddSeconds(15)
while (-not (Test-Path -LiteralPath $OriginalPath)) {
    if ([DateTime]::UtcNow -ge $deadline) { throw "Timed out restoring the disposable fixture" }
    Start-Sleep -Milliseconds 50
}
