from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from views import restore_views


DATABASE = "0123456789abcdef0123456789abcdef"
PAGE = "0123456789abcdef0123456789abcdea"
CSV = f"Review {DATABASE}_all.csv"


def notice(*rules):
    rows = "".join(f"<tr><td>{field}</td><td>{kind}</td><td>{condition}</td></tr>" for field,kind,condition in rules)
    return f"""<div><b>Metadata: Filters &amp; Sorts</b><table><tr><th>Property name</th><th>Type</th><th>Condition</th></tr>{rows}</table></div>"""


class RestoreViewsTest(unittest.TestCase):
    def archives(self, html):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        markdown = Path(directory.name) / "markdown.zip"
        companion = Path(directory.name) / "html.zip"
        with ZipFile(markdown, "w") as archive:
            archive.writestr(f"Export-md/{CSV}", "Name,Date\nAlpha,2026-10-03\n")
        with ZipFile(companion, "w") as archive:
            archive.writestr(f"Export-html/Index {PAGE}.html", f'<div class="page-body">{html}</div>')
        return restore_views(markdown, companion)

    def test_each_scoped_notice_has_its_own_view(self):
        first = notice(("Date", "Sort", "Descending"), ("Name", "Filter", ""))
        second = notice(("Name", "Sort", "Ascending"), ("Date", "Sort", "Ascending"))
        html = f'<div class="collection-content"><a href="Review%20{DATABASE}.html">Review</a>{first}{second}</div>'
        views, review = self.archives(html)
        one, two = views[CSV]
        self.assertNotEqual(one["key"], two["key"])
        self.assertIn("filters unavailable", one["name"])
        self.assertEqual(one["conditions"], [{"field": "Date", "kind": "sort", "condition": "Descending"}])
        self.assertEqual([condition["field"] for condition in two["conditions"]], ["Name", "Date"])
        self.assertEqual(review["notices"][0]["conditions"][1]["reason"], "export omits filter operator and operand")

    def test_never_falls_back_to_title_or_property_name_guess(self):
        ambiguous = notice(("Name", "Sort", "Ascending"))
        unknown_field = notice(("shortID", "Sort", "Ascending"))
        html = f'''<div class="collection-content"><h4>Review</h4><a href="missing/Review%20{DATABASE}.html">Review</a>{ambiguous}</div>
        <div class="collection-content"><a href="{CSV}">Review</a>{unknown_field}</div>'''
        views, review = self.archives(html)
        self.assertEqual(views, {})
        first, second = review["notices"]
        self.assertEqual(first["conditions"][0]["reason"], "no exact archive database anchor")
        self.assertEqual(second["conditions"][0]["reason"], "sort field does not match exactly one imported CSV header")


if __name__ == "__main__":
    unittest.main()
