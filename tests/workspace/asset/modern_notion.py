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
CHILD = "5" * 32
# The two bookmarked rows sit inside a full table, so the browser pilot also
# exercises cold row opening with unrelated siblings ahead of and behind them.
records = [f"Record {index},Other" for index in range(141)]
row_pages = [None] * len(records)
for position, code, notion_id in [(71, "First", FIRST), (77, "Second", SECOND)]:
    records[position] = f"Review,{code}"
    row_pages[position] = notion_id
CSV = ("Name,Code\n" + "\n".join(records) + "\n").encode()
CHILD_CSV = b"Name,Code\nChecklist,Child\n"
entries = {
    f"Index {HOME}.md": (
        f"# Index\n\n[First record](Reviews/Review%20{FIRST}.md)\n\n"
        f"[Second record](Reviews/Review%20{SECOND}.md)\n\n"
        "<aside>\n🧭 Quick links\n\n"
        f"[Open Reviews from callout](Reviews%20{TABLE}_all.csv)\n\n</aside>\n"
    ),
    f"Reviews {TABLE}_all.csv": CSV,
    f"Reviews/Review {FIRST}.md": "# Review\n\nCode: First\n\nBody of the first record.\n\n[First file](Files/First%20file.pdf)\n",
    f"Reviews/Review {SECOND}.md": (
        "# Review\n\nCode: Second\n\nBody of the second record.\n\n"
        "[Second file](Files/Second%20file.pdf)\n\n"
        f"[Open follow-up table](Follow-ups%20{SECOND}_all.csv)\n"
    ),
    f"Reviews/Follow-ups {SECOND}_all.csv": CHILD_CSV,
    f"Reviews/Follow-ups/Checklist {CHILD}.md": (
        "# Checklist\n\nCode: Child\n\nBody of the follow-up record.\n\n"
        "[Child file](Files/Child%20file.pdf)\n"
    ),
    "Reviews/Files/First file.pdf": b"%PDF-1.4\nFirst private attachment\n%%EOF\n",
    "Reviews/Files/Second file.pdf": b"%PDF-1.4\nSecond private attachment\n%%EOF\n",
    "Reviews/Follow-ups/Files/Child file.pdf": b"%PDF-1.4\nChild private attachment\n%%EOF\n",
    "walkup-notion-row-map.json": json.dumps({
        "version": 1,
        "tables": [
            {"notion_id": TABLE, "csv_sha256": hashlib.sha256(CSV).hexdigest(), "row_pages": row_pages},
            {"notion_id": SECOND, "csv_sha256": hashlib.sha256(CHILD_CSV).hexdigest(), "row_pages": [CHILD]},
        ],
    }),
}
archive = io.BytesIO()
with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as z:
    for path, data in entries.items():
        z.writestr(path, data)
sys.stdout.buffer.write(archive.getvalue())
