# Synthetic refactoring fixtures

These minimal drawings were generated for this repository. They contain artificial
planar and tilted curves, short parameter intervals and a single styled text.
No real engineering drawings or third-party files are included.

Run `python3 scripts/eval/refactor_gate.py /path/to/maiyulao-cad`. The checker
contains the analytic expectations and creates the PDF, directory and XREF
inputs in a temporary directory. `ezdxf` and `pikepdf` are test dependencies.
