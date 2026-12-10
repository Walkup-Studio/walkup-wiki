import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from zipfile import ZipFile

from view_witness import archive_scopes, load_view_witness, match_notices

TABLE = "a" * 32
CONTAINER = "b" * 32
SOURCE = "c" * 32
VIEW = "d" * 32
ALT = "e" * 32
KEY = "Page:1"
PATH = "Tasks " + TABLE + "_all.csv"


def config(value, layout="table"):
    return {"dataSourceUrl": "collection://" + SOURCE, "type": layout, "name": "Tasks",
            "simpleFilters": [{"id": "filter-entry",
                               "filter": {"type": "property", "property": "Status",
                                          "propertyType": "status", "operator": "status_is",
                                          "value": value}}], "sorts": [{"property": "Name", "direction": "ascending"}]}


def section(vid, body):
    return f'<view url="view://{vid}">{json.dumps(body)}</view>'


def database(identity, definitions):
    text = (f'<database url="https://app.notion.com/p/{identity}"><data-sources>'
            f'<data-source url="collection://{SOURCE}"></data-source></data-sources>'
            f'<views>{"".join(section(v, d) for v, d in definitions.items())}</views></database>')
    return {"id": identity, "metadata": {"type": "database"}, "text": text}


def direct(identity, definition):
    return {"id": "view://" + identity, "metadata": {"type": "view"}, "text": section(identity, definition)}


def run(definitions, *, nested=None, base=None):
    notices = [{"key": KEY, "path": PATH, "conditions": [
        {"kind": "filter", "field": "Status", "condition": ""},
        {"kind": "sort", "field": "Name", "condition": "Ascending"}]}]
    scopes = {KEY: {"container_id": CONTAINER, "table": TABLE}}
    base = {} if base is None else base
    db = {CONTAINER: database(CONTAINER, definitions if nested is None else nested), TABLE: database(TABLE, base)}
    return match_notices(notices, scopes, db, {v: direct(v, d) for v, d in definitions.items()})


class ViewWitness(unittest.TestCase):
    def test_multi_source_csv_requires_a_collection_witness(self):
        body = config([{"type": "is_option", "value": "Open"}])
        main = database(TABLE, {})
        main["text"] = main["text"].replace("</data-sources>",
            '<data-source url="collection://' + "f" * 32 + '"></data-source></data-sources>')
        notices = [{"key": KEY, "path": PATH, "conditions": [
            {"kind": "filter", "field": "Status", "condition": ""},
            {"kind": "sort", "field": "Name", "condition": "Ascending"}]}]
        matches, review = match_notices(notices, {KEY: {"container_id": CONTAINER, "table": TABLE}},
            {CONTAINER: database(CONTAINER, {VIEW: body}), TABLE: main}, {VIEW: direct(VIEW, body)})
        self.assertFalse(matches)
        self.assertIn("unique backing data source", review[KEY]["reason"])

    def test_archive_uses_exact_embedded_container_id(self):
        page = f"Original {TABLE}.html"
        anchor = f"{page}:1"
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "notion.zip"
            with ZipFile(path, "w") as z:
                z.writestr(page, f'<article id="{TABLE}"><div class="page-body">'
                           f'<div class="collection-content" id="{CONTAINER}"><div>'
                           '<b>Metadata: Filters &amp; Sorts</b><table>'
                           '<tr><td>Property name</td><td>Type</td><td>Condition</td></tr>'
                           '<tr><td>Status</td><td>Filter</td><td></td></tr></table>'
                           '</div></div></div></article>')
            self.assertEqual(archive_scopes(path, [{"key": anchor, "path": PATH}]),
                             {anchor: {"container_id": CONTAINER, "table": TABLE}})

    def test_base_database_view_cannot_stand_in_for_linked_container(self):
        matches, review = run({}, base={VIEW: config("Open")})
        self.assertFalse(matches)
        self.assertIn("no original view", review[KEY]["reason"])

    def test_unique_scope_with_direct_receipt(self):
        src = config("Open")
        with_extras = dict(src, wrapProperties=True)
        matches, review = run({VIEW: with_extras}, nested={VIEW: src})
        self.assertFalse(review)
        self.assertEqual(VIEW, matches[KEY]["view_id"])
        self.assertIn(VIEW, matches[KEY]["receipt_sha256"]["views"])
        self.assertTrue(matches[KEY]["config"]["wrapProperties"])

    def test_grouped_filter_scope_requires_complete_multiplicity(self):
        src = config("Open")
        src["advancedFilter"] = {"type": "group", "operator": "or", "filters": [src["simpleFilters"][0]["filter"]]}
        matches, review = run({VIEW: src})
        self.assertFalse(matches)
        self.assertIn("no original view", review[KEY]["reason"])

    def test_consensus_across_two_layouts_preserves_rules_and_both_ids(self):
        matches, review = run({VIEW: config("Open"), ALT: config("Open", "board")})
        self.assertFalse(review)
        self.assertIsNone(matches[KEY]["view_id"])
        self.assertEqual({VIEW, ALT}, set(matches[KEY]["candidate_view_ids"]))
        self.assertNotIn("type", matches[KEY]["config"])

    def test_distinct_operands_and_cross_receipt_drift_are_reported(self):
        matches, review = run({VIEW: config("Open"), ALT: config("Closed")})
        self.assertFalse(matches)
        self.assertEqual(2, len(review[KEY]["conflicting_definitions"]))
        matches, review = run({VIEW: config("Open")}, nested={VIEW: config("Closed")})
        self.assertFalse(matches)
        self.assertIn("differ", review[KEY]["reason"])

    def test_source_digest_validated_before_use(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "source.json"
            path.write_text(json.dumps({"version": 1, "databases": {}, "views": {}}))
            self.assertEqual(({}, {}), load_view_witness(path, hashlib.sha256(path.read_bytes()).hexdigest()))
            with self.assertRaises(ValueError):
                load_view_witness(path, "0" * 64)


if __name__ == "__main__":
    unittest.main()
