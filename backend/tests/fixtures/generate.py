"""Regenerates the document-validation fixtures (task 7.1).

Run from backend/tests/fixtures (needs pypdf and Pillow; see README.md):
    python generate.py
Every file is synthetic: blank pages and flat colors, no real documents.
"""
import io
import struct
import zlib

from PIL import Image
from pypdf import PdfReader, PdfWriter
from pypdf.constants import UserAccessPermissions as Perm

# Printing and text/graphics extraction blocked; everything else allowed.
RESTRICTED = Perm.all() & ~(Perm.PRINT | Perm.PRINT_TO_REPRESENTATION | Perm.EXTRACT)


def pdf(
    pages: int,
    path: str,
    user_password: str | None = None,
    owner_password: str | None = None,
    permissions: Perm = Perm.all(),
    algorithm: str = "AES-256",
) -> None:
    writer = PdfWriter()
    for _ in range(pages):
        writer.add_blank_page(width=595, height=842)  # A4 in points
    if user_password is not None:
        writer.encrypt(
            user_password=user_password,
            owner_password=owner_password,
            permissions_flag=permissions,
            algorithm=algorithm,
        )
    with open(path, "wb") as f:
        writer.write(f)


def png_chunk(kind: bytes, data: bytes) -> bytes:
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


def pixel_bomb_png(path: str) -> None:
    """A tiny PNG whose header declares 100000 x 100000 pixels."""
    ihdr = struct.pack(">IIBBBBB", 100_000, 100_000, 8, 0, 0, 0, 0)  # 8-bit grayscale
    idat = zlib.compress(b"\x00" * 64)
    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n" + png_chunk(b"IHDR", ihdr) + png_chunk(b"IDAT", idat) + png_chunk(b"IEND", b""))


def main() -> None:
    pdf(1, "pdf-1-page.pdf")
    pdf(6, "pdf-6-pages.pdf")
    pdf(20, "pdf-20-pages.pdf")
    pdf(21, "pdf-21-pages.pdf")
    # Needs a password to open.
    pdf(2, "pdf-encrypted.pdf", user_password="fixture-password", owner_password="fixture-password-owner")
    # Open without a password (empty user password); only permissions restricted.
    for algorithm, name in [("AES-256", "pdf-restricted-aes.pdf"), ("RC4-128", "pdf-restricted-rc4.pdf")]:
        pdf(3, name, user_password="", owner_password="fixture-owner", permissions=RESTRICTED, algorithm=algorithm)

    # PDF magic bytes, structure destroyed: keep the header, scramble the rest.
    good = open("pdf-1-page.pdf", "rb").read()
    corrupt = good[:16] + bytes((b * 7 + 3) % 256 for b in good[16:400]) + b"\n%%EOF\n"
    open("pdf-corrupt.pdf", "wb").write(corrupt)

    frames = [Image.new("L", (64, 64), shade) for shade in (0, 128, 255)]
    frames[0].save("tiff-3-frames.tiff", save_all=True, append_images=frames[1:], compression="tiff_deflate")
    Image.new("RGB", (120, 80), (200, 30, 30)).save("image.png")
    Image.new("RGB", (120, 80), (30, 30, 200)).save("image.jpg", quality=85)
    pixel_bomb_png("png-pixel-bomb.png")

    # Not a document: a Windows executable stub, named like a PDF.
    open("not-a-document.pdf", "wb").write(b"MZ\x90\x00\x03\x00\x00\x00" + b"\x00" * 56 + b"This program cannot be run in DOS mode.\r\n")

    # Read everything back with independent tooling.
    for name, pages in [("pdf-1-page.pdf", 1), ("pdf-6-pages.pdf", 6), ("pdf-20-pages.pdf", 20), ("pdf-21-pages.pdf", 21)]:
        assert len(PdfReader(name).pages) == pages, name
    enc = PdfReader("pdf-encrypted.pdf")
    assert enc.is_encrypted
    assert not enc.decrypt(""), "needs a password to open"
    enc = PdfReader("pdf-encrypted.pdf")
    assert enc.decrypt("fixture-password") and len(enc.pages) == 2
    for name in ["pdf-restricted-aes.pdf", "pdf-restricted-rc4.pdf"]:
        r = PdfReader(name)
        assert r.is_encrypted, name
        assert r.decrypt(""), f"{name} opens without a password"
        assert len(r.pages) == 3, name
        assert not r.user_access_permissions & Perm.PRINT, f"{name} blocks printing"
    try:
        PdfReader(io.BytesIO(corrupt), strict=True).pages[0]
        raise SystemExit("corrupt PDF unexpectedly parsed")
    except SystemExit:
        raise
    except Exception:
        pass
    tiff = Image.open("tiff-3-frames.tiff")
    assert tiff.n_frames == 3
    assert Image.open("image.png").format == "PNG"
    assert Image.open("image.jpg").format == "JPEG"
    print("fixtures written and verified")


if __name__ == "__main__":
    main()
