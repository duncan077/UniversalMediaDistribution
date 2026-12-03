"""Build a Windows/Linux release executable and portable ZIP for UMD WebView Crawler."""
import argparse
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import zipfile

CRAWLER = Path(__file__).resolve().parent
WORKSPACE = CRAWLER.parent
CONFIG = json.loads((CRAWLER / "tauri.conf.json").read_text(encoding="utf-8"))
WINDOWS = sys.platform == "win32"
EXECUTABLE = "umd-crawler.exe" if WINDOWS else "umd-crawler"


def binary_architecture(binary: Path) -> str:
    with binary.open("rb") as source:
        header = source.read(64)
        if WINDOWS and header[:2] == b"MZ":
            source.seek(struct.unpack_from("<I", header, 60)[0])
            if source.read(4) == b"PE\0\0":
                machine = int.from_bytes(source.read(2), "little")
                return {0x8664: "x64", 0xAA64: "arm64", 0x14C: "x86"}[machine]
        elif not WINDOWS and header[:4] == b"\x7fELF" and header[4:6] == b"\x02\x01":
            return {62: "x64", 183: "arm64"}[struct.unpack_from("<H", header, 18)[0]]
    raise ValueError(f"Unexpected executable format in {binary}")


def build() -> Path:
    subprocess.run(
        [
            "cargo",
            "build",
            "--manifest-path",
            str(WORKSPACE / "Cargo.toml"),
            "-p",
            "umd-crawler",
            "--release",
            "--features",
            "custom-protocol",
        ],
        cwd=WORKSPACE.parent,
        check=True,
    )
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=WORKSPACE,
        text=True,
    )
    return Path(json.loads(metadata)["target_directory"]) / "release" / EXECUTABLE


def package(binary: Path, output: Path) -> Path:
    arch = binary_architecture(binary)
    runtime = f"{'win' if WINDOWS else 'linux'}-{arch}"
    version = CONFIG["version"]
    output.mkdir(parents=True, exist_ok=True)
    final = output / f"UMD-WebView-Crawler-{version}-{runtime}.zip"
    with tempfile.TemporaryDirectory(dir=output) as temp:
        archive_path = Path(temp) / final.name
        with zipfile.ZipFile(archive_path, "w", zipfile.ZIP_DEFLATED) as archive:
            archive.write(binary, EXECUTABLE)
            readme = (
                "Extraé umd-crawler.exe y ejecutalo directamente.\n"
                "Requiere Microsoft Edge WebView2 Runtime (incluido en Windows 10/11).\n\n"
                "Uso:\n"
                "1. Activá únicamente los proveedores que quieras extraer mediante WebView.\n"
                "2. En 'Extracción', elegí el modo en serie o hasta cuatro proveedores en paralelo.\n"
                "3. Para enviar directamente, generá una clave de envío en Admin y conectá el extractor "
                "en 'Envío directo al servidor'.\n"
                "4. Pulsá 'Extraer habilitados'. Los pendientes se reintentan cuando vuelve la conexión.\n\n"
                "Para guardar una copia manual, usá 'Exportar JSON para Admin'.\n\n"
                "'Bloquear anuncios' viene activado. El cambio se aplica al abrir los WebViews.\n\n"
                "Los datos locales (crawler.db y catalog.db) se guardan en el directorio AppData del usuario\n"
                "(podés cambiarlo con la variable de entorno UMD_CRAWLER_DATA_DIRECTORY).\n"
            )
            license_path = WORKSPACE.parent / "LICENSE"
            if license_path.exists():
                readme += "\nLicencia de Universal Media Distribution\n\n" + license_path.read_text(encoding="utf-8")
            archive.writestr("LEEME.txt", readme)
        os.replace(archive_path, final)
    return final


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, help="Release executable already built from this checkout")
    parser.add_argument("--output", type=Path, default=WORKSPACE.parent / "artifacts/crawler")
    args = parser.parse_args()
    print(package(args.binary or build(), args.output))
