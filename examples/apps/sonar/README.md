# Sonar

[Install](../README.md) and open the map. Click a probe to inspect its last 48 observations. Sweep asks the probes to report now. Each machine times a request to the station, then returns a sample by signal every 10 seconds. Labels show application round trips including processing and retries. Distance and angle on the radar are decorative.

The station retains samples in memory. Machines that never reached it have no row. After 30 seconds without a sample the row says Silent. Missed attempts are counted on the next successful report. The full list remains available on larger meshes where the map highlights just the station and selection. No direct inbound network port or additional grant is required.
