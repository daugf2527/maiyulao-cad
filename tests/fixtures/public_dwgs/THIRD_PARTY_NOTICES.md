# Third-Party CAD Sample Notices

All `.dwg` test fixtures in this directory are non-copyleft public sample files used exclusively for in-repository CI interoperability verification (zero GPLv2/GPLv3 / LibreDWG fixtures, and excluded from all binary, npm, PyPI, and Docker distributions).

For per-file SHA-256 digests, byte sizes, exact upstream URLs, and license classifications, see [`PROVENANCE.md`](./PROVENANCE.md) and [`../PROVENANCE.md`](../PROVENANCE.md).

| File(s) | Upstream Source | License / Terms |
|---|---|---|
| `sample_AC1014.dwg`, `sample_AC1015.dwg`, `sample_AC1018.dwg`, `ACadSharp_geoloc.dwg` | `DomCR/ACadSharp` (`https://github.com/DomCR/ACadSharp/tree/master/samples`) | `MIT` (`https://github.com/DomCR/ACadSharp/blob/master/LICENSE`) |
| `canteen.dwg`, `map-of-uae.dwg` | `mlightcad/cad-data` (`https://github.com/mlightcad/cad-data/tree/main/data`) | `LicenseRef-mlightcad-Public-Test-Data` (public CAD test fixture collection; excluded from release packages) |
| `architectural_example-imperial.dwg`, `blocks_and_tables_-_metric.dwg`, `lineweights.dwg`, `mechanical_example-imperial.dwg`, `plot_screening_and_fill_patterns.dwg`, `title_block-iso.dwg`, `xref_office/*` | Autodesk Official Public AutoCAD Sample & Tutorial Files (`https://download.autodesk.com/us/samplefiles/acad/`) | `LicenseRef-Autodesk-Public-Sample` (copyright Autodesk, Inc.; CI interoperability test-only, excluded from release packages) |
