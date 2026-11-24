"""Merge pages downloaded with `wttgnstnsrc --page DOC,PAGE --pdf` into a document's PDF.

The scraper writes the new pages to pdf/<doc>.pages.pdf. This script merges them into
pdf/<doc>.pdf in the order of the document's page listing on wittgensteinsource.org,
without re-encoding the pages already in the PDF. It uses each PDF page's bookmark (the
page name, written by the scraper) to identify it. The old PDF is kept as
pdf/<doc>.pdf.bak.

Usage:
    uv run --with pypdf splice_pdf.py [--destination facsimiles/2000px] DOC [DOC ...]
"""

import argparse
import re
import sys
import urllib.request
from pathlib import Path

from pypdf import PdfReader, PdfWriter

SOURCE = "http://www.wittgensteinsource.org"
COLLECTION = "/agora_show_collection_list/1?customMenu=1"


def fetch(url: str) -> str:
    return urllib.request.urlopen(url, timeout=120).read().decode()


def listing_order(doc: str, doc_urls: dict[str, str]) -> list[str]:
    html = fetch(SOURCE + doc_urls[doc])
    return [p for d, p in re.findall(r'data-title="([^",]+),([^"]+)"', html) if d == doc]


def pages_by_name(reader: PdfReader) -> dict:
    return {o.title: reader.pages[reader.get_destination_page_number(o)] for o in reader.outline}


def splice(doc: str, pdf_dir: Path, order: list[str]) -> None:
    full_path, new_path = pdf_dir / f"{doc}.pdf", pdf_dir / f"{doc}.pages.pdf"
    old, new = PdfReader(full_path), PdfReader(new_path)
    old_pages, new_pages = pages_by_name(old), pages_by_name(new)
    if len(old_pages) != len(old.pages):
        sys.exit(f"{full_path}: {len(old.pages)} pages but {len(old_pages)} bookmarks, can't identify pages")
    unknown = (set(old_pages) | set(new_pages)) - set(order)
    if unknown:
        sys.exit(f"{doc}: pages not in the source listing: {sorted(unknown)}")

    writer = PdfWriter()
    for name in order:
        page = old_pages.get(name) or new_pages.get(name)
        if page is None:
            print(f"  {doc}: {name} is listed but in neither PDF, skipped")
            continue
        writer.add_page(page)
        writer.add_outline_item(title=name, page_number=len(writer.pages) - 1)

    tmp_path = pdf_dir / f"{doc}.pdf.tmp"
    with open(tmp_path, "wb") as f:
        writer.write(f)
    full_path.rename(pdf_dir / f"{doc}.pdf.bak")
    tmp_path.rename(full_path)
    new_path.unlink()
    added = [n for n in order if n in new_pages and n not in old_pages]
    print(f"{full_path}: {len(old.pages)} -> {len(writer.pages)} pages (added {', '.join(added)})")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--destination", default="facsimiles/2000px", help="base dir containing pdf/")
    parser.add_argument("docs", nargs="+")
    args = parser.parse_args()

    doc_urls = dict(re.findall(r'data-verticalTitle="(\S+) Facsimile"[^>]*data-url="([^"]+)"', fetch(SOURCE + COLLECTION)))
    for doc in args.docs:
        splice(doc, Path(args.destination) / "pdf", listing_order(doc, doc_urls))


if __name__ == "__main__":
    main()
