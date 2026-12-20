# usage.transcriptDrivers goldens

Node's real usage formats for Grok (`packages/provider-grok/src/server/usage.ts`), Pi and Omp
(`packages/provider-pi/src/server/usage.ts`, `makePiUsageReader`) and Muse
(`packages/provider-muse/src/server/usage.ts`) on the synthetic lines of `scenario.json`: the
records of each line, and for Pi and Omp the scan state after it. Then the Grok, Pi and Omp
readers' `directories` for each listed environment, with the home directory in a fresh temp
directory (`<root>` in paths). Fake ids and models only; no real transcript or home is read.

## Recording

```sh
# cwd: a directory whose node_modules is a checkout's apps/server/node_modules
ORTRES_SRC=file:///path/to/checkout/ node record.mts scenario.json > node.ndjson
```
