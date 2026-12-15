param(
    [Parameter(Mandatory = $true)]
    [string]$Name,
    [int]$Seconds = 60,
    [Parameter(Mandatory = $true)]
    [int]$PeakMb,
    [int]$IdleMb = -1
)

$ErrorActionPreference = 'Stop'

$memcheck = Join-Path $PSScriptRoot 'memcheck.ps1'
# memcheck exits 2 when it finds no process and leaves LASTEXITCODE alone on success.
$global:LASTEXITCODE = 0
$output = @(& $memcheck -Name $Name -Seconds $Seconds 2>&1 | ForEach-Object { $_.ToString() })
$memcheckExit = $LASTEXITCODE

$peak = $null
$idle = $null
$processes = $null
foreach ($line in $output) {
    if ($line -match '^PEAK_MB=(\d+)$') {
        $peak = [int]$Matches[1]
    } elseif ($line -match '^IDLE_MB=(\d+)$') {
        $idle = [int]$Matches[1]
    } elseif ($line -match '^PROCESSES=(.*)$') {
        $processes = $Matches[1]
    }
}

if ($memcheckExit -ne 0 -or @($output | Where-Object { $_ -eq 'NOT_FOUND' }).Count -gt 0) {
    Write-Output ("RAMGATE ERROR no process named '{0}' was found." -f $Name)
    exit 2
}
if ($null -eq $peak -or $null -eq $idle -or $null -eq $processes) {
    Write-Output ("RAMGATE ERROR could not read PEAK_MB, IDLE_MB and PROCESSES for '{0}' from memcheck." -f $Name)
    exit 2
}
if ($peak -eq 0) {
    Write-Output ("RAMGATE ERROR no process named '{0}' was found." -f $Name)
    exit 2
}

$checkIdle = $PSBoundParameters.ContainsKey('IdleMb')
$failed = $peak -gt $PeakMb -or ($checkIdle -and $idle -gt $IdleMb)
$idleLimit = if ($checkIdle) { "$IdleMb" } else { '-' }

if ($failed) {
    Write-Output ("RAMGATE FAIL peak={0}/{1} idle={2}/{3}" -f $peak, $PeakMb, $idle, $idleLimit)
    Write-Output ('PROCESSES={0}' -f $processes)
    exit 1
}

Write-Output ("RAMGATE PASS peak={0}/{1} idle={2}/{3}" -f $peak, $PeakMb, $idle, $idleLimit)
Write-Output ('PROCESSES={0}' -f $processes)
exit 0
