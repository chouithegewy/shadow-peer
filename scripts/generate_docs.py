#!/usr/bin/env python3
"""Simple documentation generator for the wasm-router project.
It reads key source files and writes a consolidated markdown document.
This script is intended to be run by the watch_and_update.sh script.
"""
import pathlib, sys, subprocess, json

repo_root = pathlib.Path(__file__).resolve().parents[1]
output_path = repo_root / "docs" / "PROJECT_DOCUMENTATION.md"

def gather_cargo_toml():
    path = repo_root / "Cargo.toml"
    return path.read_text()

def gather_lib_rs():
    path = repo_root / "src" / "lib.rs"
    return path.read_text()

def main():
    content = f"# Auto‑generated Documentation\n\nCreated at {pathlib.Path().resolve()}\n\n## Cargo.toml\n```
{gather_cargo_toml()}
```\n\n## src/lib.rs\n```
{gather_lib_rs()}
```\n"
    output_path.write_text(content)
    print(f"Documentation regenerated: {output_path}")

if __name__ == "__main__":
    main()
