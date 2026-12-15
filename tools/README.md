# Tools

## ramgate.ps1

Runs `memcheck.ps1` and fails when the measured RAM exceeds a budget.

```powershell
pwsh -File tools/ramgate.ps1 -Name ortresd -Seconds 60 -PeakMb 30 [-IdleMb 20]
```

Prints `RAMGATE PASS|FAIL peak=<n>/<PeakMb> idle=<n>/<IdleMb>` and the `PROCESSES=` line.

Exit codes: `0` pass, `1` peak or idle over budget, `2` memcheck output could not be read or the process was not found.
