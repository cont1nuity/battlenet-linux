# Test fixtures

`versions.bpsv`, `cdns.bpsv`, `buildconfig.txt` and `cdnconfig.txt` are plain tables and configs from Blizzard's public
patch service.

The binary files the TACT tests also read (`*.blte`, `*.index`, `archive1.data.head`) are Blizzard's data and are not part
of this repository. Without them those tests skip themselves.
