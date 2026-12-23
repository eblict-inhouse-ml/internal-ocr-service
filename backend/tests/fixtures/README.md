# Document-validation fixtures

Synthetic files only (blank pages, flat colours); no real documents. Used by the
validation tests (tasks 7.3 / 7.4).

| File | Content | Expected outcome |
|---|---|---|
| `pdf-1-page.pdf` | 1 blank A4 page | accepted, 1 page |
| `pdf-6-pages.pdf` | 6 pages | rejected with `PAGE_LIMIT_EXCEEDED` under `OCR_MAX_PAGES=5` |
| `pdf-20-pages.pdf` | 20 pages | accepted under the default limit |
| `pdf-21-pages.pdf` | 21 pages | 422 `PAGE_LIMIT_EXCEEDED {pages: 21, maxPages: 20}` |
| `pdf-encrypted.pdf` | 2 pages, AES-256, needs password `fixture-password` to open | 422 `DOCUMENT_ENCRYPTED` |
| `pdf-restricted-aes.pdf` | 3 pages, AES-256, empty user password, printing and copying blocked | accepted, 3 pages |
| `pdf-restricted-rc4.pdf` | same, RC4-128 | accepted, 3 pages |
| `pdf-corrupt.pdf` | `%PDF-` header, scrambled body | 422 `DOCUMENT_UNREADABLE` |
| `tiff-3-frames.tiff` | 3 grayscale 64×64 frames, deflate | accepted, 3 pages |
| `image.png` | 120×80 RGB | accepted, 1 page, PNG |
| `image.jpg` | 120×80 RGB baseline JPEG | accepted, 1 page, JPEG |
| `png-pixel-bomb.png` | 69-byte PNG whose IHDR declares 100000×100000 | 422 `IMAGE_TOO_LARGE` |
| `not-a-document.pdf` | DOS/PE `MZ` stub named `.pdf` | 415 `UNSUPPORTED_MEDIA_TYPE` |

## Regenerating

```sh
cd backend/tests/fixtures
docker run --rm -v "$PWD:/fx" -w /fx -u "$(id -u):$(id -g)" -e HOME=/tmp python:3.12.8-slim \
  sh -c 'pip install -q --user pypdf Pillow cryptography && python generate.py'
```

`generate.py` reads every file back with pypdf and Pillow before it exits.
Pillow refuses to open `png-pixel-bomb.png` (`DecompressionBombError`), which is
the point of that fixture.
