param(
    [Parameter(Mandatory = $true)]
    [string]$Name,
    [int]$Seconds = 60,
    [int]$IntervalMs = 500
)

$ErrorActionPreference = 'Stop'

$exeName = "$Name.exe"
$durationMs = [Math]::Max(1, $Seconds) * 1000
$interval = [Math]::Max(1, $IntervalMs)
$clock = [System.Diagnostics.Stopwatch]::StartNew()
$samples = New-Object System.Collections.ArrayList
$nextSampleAt = 0

while ($true) {
    $elapsed = $clock.ElapsedMilliseconds
    $processes = @(Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId, Name, PrivatePageCount)

    $byId = @{}
    $children = @{}
    foreach ($process in $processes) {
        $id = [uint32]$process.ProcessId
        $parentId = [uint32]$process.ParentProcessId
        $byId[$id] = $process
        if (-not $children.ContainsKey($parentId)) {
            $children[$parentId] = New-Object System.Collections.ArrayList
        }
        [void]$children[$parentId].Add($id)
    }

    $roots = @($processes | Where-Object { $_.Name -ieq $exeName })
    if ($samples.Count -eq 0 -and $roots.Count -eq 0) {
        Write-Output 'NOT_FOUND'
        exit 2
    }

    $ids = New-Object 'System.Collections.Generic.HashSet[uint32]'
    $queue = New-Object 'System.Collections.Generic.Queue[uint32]'
    foreach ($root in $roots) {
        $rootId = [uint32]$root.ProcessId
        if ($ids.Add($rootId)) {
            $queue.Enqueue($rootId)
        }
    }
    while ($queue.Count -gt 0) {
        $id = $queue.Dequeue()
        if (-not $children.ContainsKey($id)) {
            continue
        }
        foreach ($childId in $children[$id]) {
            if ($ids.Add([uint32]$childId)) {
                $queue.Enqueue([uint32]$childId)
            }
        }
    }

    [uint64]$sum = 0
    $entries = @()
    foreach ($id in ($ids | Sort-Object)) {
        $process = $byId[[uint32]$id]
        if ($null -eq $process) {
            continue
        }
        [uint64]$bytes = 0
        if ($null -ne $process.PrivatePageCount) {
            $bytes = [uint64]$process.PrivatePageCount
        }
        $sum += $bytes
        $entries += [pscustomobject]@{
            Name  = $process.Name
            Bytes = $bytes
        }
    }

    [void]$samples.Add([pscustomobject]@{
            AtMs      = $elapsed
            Bytes     = $sum
            Processes = $entries
        })

    $nextSampleAt += $interval
    if ($clock.ElapsedMilliseconds -ge $durationMs) {
        break
    }
    $delay = $nextSampleAt - $clock.ElapsedMilliseconds
    if ($delay -gt 0) {
        Start-Sleep -Milliseconds $delay
    }
}

$peak = ($samples | Measure-Object -Property Bytes -Maximum).Maximum
$idleFrom = [Math]::Max(0, $durationMs - 10000)
$idle = @($samples | Where-Object { $_.AtMs -ge $idleFrom })
$idleAverage = 0
if ($idle.Count -gt 0) {
    [uint64]$idleTotal = 0
    foreach ($sample in $idle) {
        $idleTotal += [uint64]$sample.Bytes
    }
    $idleAverage = $idleTotal / $idle.Count
}

$last = $samples[$samples.Count - 1]
$processText = ($last.Processes | ForEach-Object {
        '{0}:{1}' -f $_.Name, [int][Math]::Round($_.Bytes / 1MB)
    }) -join ','

Write-Output ('PEAK_MB={0}' -f [int][Math]::Round($peak / 1MB))
Write-Output ('IDLE_MB={0}' -f [int][Math]::Round($idleAverage / 1MB))
Write-Output ('PROCESSES={0}' -f $processText)
