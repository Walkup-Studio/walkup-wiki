"""Write a synthetic modern Notion export for the disposable Wiki pilot."""
import hashlib
import io
import json
import sys
import zipfile

TABLE = "1" * 32
FIRST = "2" * 32
SECOND = "3" * 32
HOME = "4" * 32
CSV = b"Name,Code\nReview,First\nReview,Second\n"
entries = {
    f"Index {HOME}.md": f"# Index\n\n[Second record](Reviews/Review%20{SECOND}.md)\n",
    f"Reviews {TABLE}_all.csv": CSV,
    f"Reviews/Review {FIRST}.md": "# Review\n\nCode: First\n\nBody of the first record.\n\n[First file](Files/First%20file.pdf)\n",
    f"Reviews/Review {SECOND}.md": "# Review\n\nCode: Second\n\nBody of the second record.\n\n[Second file](Files/Second%20file.pdf)\n",
    "Reviews/Files/First file.pdf": b"%PDF-1.4\nFirst private attachment\n%%EOF\n",
    "Reviews/Files/Second file.pdf": b"%PDF-1.4\nSecond private attachment\n%%EOF\n",
    "walkup-notion-row-map.json": json.dumps({
        "version": 1,
        "tables": [{"notion_id": TABLE, "csv_sha256": hashlib.sha256(CSV).hexdigest(), "row_pages": [FIRST, SECOND]}],
    }),
}
archive = io.BytesIO()
with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as z:
    for path, data in entries.items():
        z.writestr(path, data)
sys.stdout.buffer.write(archive.getvalue())
