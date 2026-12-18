# `public_dwgs` Provenance & License Evidence

See the master repository fixture manifest at [`../PROVENANCE.md`](../PROVENANCE.md) for the complete machine-verified SHA-256 table and packaging exclusion audit covering all 34 tracked files under `tests/fixtures/`.

## Summary of the 15 Public DWG Regression Samples

| Relative Path | Bytes | DWG Header | License Classification | SHA-256 | Upstream URL / Reference |
| :--- | ---: | :---: | :--- | :--- | :--- |
| `ACadSharp_geoloc.dwg` | 46960 | `AC1032` | `MIT` | `2dbed5bb66ae0e730cec80b70c0ef27c87633647503bf850a331448f9585cf95` | `https://raw.githubusercontent.com/DomCR/ACadSharp/master/samples/geolocation/geoloc.dwg` |
| `sample_AC1014.dwg` | 1312281 | `AC1014` | `MIT` | `d1ec4519be14ac49ecab5ec024ad951271e00261a1851f623a784a97ba6ede73` | `https://raw.githubusercontent.com/DomCR/ACadSharp/master/samples/sample_AC1014.dwg` |
| `sample_AC1015.dwg` | 1297511 | `AC1015` | `MIT` | `8ffbdc713f5838cbbb1596a8422e2b607e5c9e79921e852cbb5abee4af76ea4e` | `https://raw.githubusercontent.com/DomCR/ACadSharp/master/samples/sample_AC1015.dwg` |
| `sample_AC1018.dwg` | 1097214 | `AC1018` | `MIT` | `7d26f908516ec5fb89cc8054af33aff233b68a7b63208bbc5b7f9f4d9bff9866` | `https://raw.githubusercontent.com/DomCR/ACadSharp/master/samples/sample_AC1018.dwg` |
| `canteen.dwg` | 2618816 | `AC1021` | `LicenseRef-mlightcad-Public-Test-Data` | `818f54cd3b413ce3ab00a6aa849bc29cd8cc8581a39fc31a723691f40141fdbc` | `https://raw.githubusercontent.com/mlightcad/cad-data/main/data/canteen.dwg` |
| `map-of-uae.dwg` | 195040 | `AC1021` | `LicenseRef-mlightcad-Public-Test-Data` | `b154073d6edd9b074d5bca40e7ad34bd8b75e89ca67ffb4cc99e10f4f3eb14bc` | `https://raw.githubusercontent.com/mlightcad/cad-data/main/data/map-of-uae.dwg` |
| `architectural_example-imperial.dwg` | 148638 | `AC1024` | `LicenseRef-Autodesk-Public-Sample` | `52d14a7bdb946099d3cf16fd276d19bd8924348fd02b2ddd0003cd4f6b34cce7` | `https://download.autodesk.com/us/samplefiles/acad/architectural_example-imperial.dwg` |
| `blocks_and_tables_-_metric.dwg` | 258848 | `AC1021` | `LicenseRef-Autodesk-Public-Sample` | `7d5507da05fb70ba55875d99e676524ca2caa0ed7a5582ad130c3c06e8d925f1` | `https://download.autodesk.com/us/samplefiles/acad/blocks_and_tables_-_metric.dwg` |
| `lineweights.dwg` | 58496 | `AC1021` | `LicenseRef-Autodesk-Public-Sample` | `ad2656f141675aeda06ede347f8921516700b60a0f5ba17af042419be5397b4d` | `https://download.autodesk.com/us/samplefiles/acad/lineweights.dwg` |
| `mechanical_example-imperial.dwg` | 142267 | `AC1024` | `LicenseRef-Autodesk-Public-Sample` | `854c8ebed8726add72ba4a9a2a19ba0d010372f5cadefb40e648cdf881cad858` | `https://download.autodesk.com/us/samplefiles/acad/mechanical_example-imperial.dwg` |
| `plot_screening_and_fill_patterns.dwg` | 85952 | `AC1021` | `LicenseRef-Autodesk-Public-Sample` | `3eb8c946863ca733a289813589ecee8ea383aa63b4c5fa2a22fe31feacf02f71` | `https://download.autodesk.com/us/samplefiles/acad/plot_screening_and_fill_patterns.dwg` |
| `title_block-iso.dwg` | 128233 | `AC1024` | `LicenseRef-Autodesk-Public-Sample` | `b874d82c5ee04f8a4fa6e907408c4ed770ee8208740fe4e1eb0f96fb2f793bc2` | `https://download.autodesk.com/us/samplefiles/acad/title_block-iso.dwg` |
| `xref_office/Landscaping_REV1.dwg` | 35568 | `AC1027` | `LicenseRef-Autodesk-Public-Sample` | `5183aaa03b7db73bbb0a1d55c6a5fa3b9591770624e99d85afc293b8eeb932f3` | Autodesk AutoCAD Public Tutorial Exercise Set ("Work With External References", `https://help.autodesk.com/view/ACD/ENU/`) |
| `xref_office/new-office-layout-with-xref.dwg` | 3399507 | `AC1032` | `LicenseRef-Autodesk-Public-Sample` | `888bddafa982205d09f631a7269ebf071a4e8b185f063fd67822a80c3f2e166d` | Autodesk AutoCAD Public Tutorial Exercise Set ("Work With External References", `https://help.autodesk.com/view/ACD/ENU/`) |
| `xref_office/title-block.dwg` | 35476 | `AC1032` | `LicenseRef-Autodesk-Public-Sample` | `63918b393e8a4bd31976972a34f4581f0a890257e7474a5b44f8602734b500db` | Autodesk AutoCAD Public Tutorial Exercise Set ("Work With External References", `https://help.autodesk.com/view/ACD/ENU/`) |

None of these test fixtures are shipped in release binaries, npm packages, PyPI wheels/sdists, or Docker images. Zero GPL / LibreDWG files are tracked in Git.
