# What each step from an empty window to the app's shell costs.
param([string]$Program, [string]$Out)
$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$lines = @("| Step | Private MiB | Threads | Largest allocations, MiB |", "| --- | --- | --- | --- |")
foreach ($stage in "window", "kit", "fonts", "icons", "markdown", "code", "shell", "set", "rust", "ts", "dropped") {
  $said = Join-Path $Out "$stage.log"
  $app = Start-Process -FilePath $Program -ArgumentList $stage -PassThru -RedirectStandardError $said
  Start-Sleep -Seconds 10
  if ($app.HasExited) { throw "The step $stage ended with code $($app.ExitCode)" }
  $map = & (Join-Path $PSScriptRoot "map.ps1") -Id $app.Id
  Stop-Process -Id $app.Id -Force
  $map | Set-Content (Join-Path $Out "$stage.json")
  $value = $map | ConvertFrom-Json
  $lines += "| $stage | $($value.privateMiB) | $($value.threads) | $($value.largestMiB -join ', ') |"
  Write-Output "$stage $map"
  Get-Content $said
}
if ($env:GITHUB_STEP_SUMMARY) { $lines | Add-Content $env:GITHUB_STEP_SUMMARY }
