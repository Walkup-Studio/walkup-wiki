"""Offline tests with synthetic names and IDs."""
import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from people import PeopleWitness, build_people


TABLE = "a" * 32
PAGE = "b" * 32
ONE = "1" * 32
TWO = "2" * 32


def chip(label, uid=None):
    attribute = f' data-user-id="{uid}"' if uid else ""
    return (f'<span class="user"{attribute}><span class="icon text-icon user-icon">'
            f'<span class="user-icon-inner">X</span></span>{label}</span>')


def prop(name, users, kind="person"):
    return (f'<tr class="property-row property-row-{kind}"><th>{name}</th>'
            f'<td>{"".join(users)}</td></tr>')


def recover(properties, *, values=None, witness=None, page=PAGE):
    source = f'<article id="{page}"><table class="properties">{properties}</table></article>'
    return build_people(TABLE, ["Name", "Assignee"], [["Record", values or ""]], [PAGE],
                        lambda _: source, witness=witness)


class ArchivedPeople(unittest.TestCase):
    def test_order_repeated_labels_and_separate_unnamed_field(self):
        result = recover(prop("Assignee", [chip("T. &amp; T.", ONE), chip("Alex"), chip("Alex")])
                         + prop("", [chip("Unknown contributor")], "created_by"))
        self.assertEqual(result.rows[0], ["Record", "T. & T., Alex, Alex", "Unknown contributor"])
        self.assertEqual(result.headers[-1], "Unnamed Notion creator")
        self.assertTrue(result.columns[-1]["append"])
        self.assertEqual(result.columns[0]["cells"][0]["users"],
                         [{"label": "T. & T.", "notion_user_id": ONE},
                          {"label": "Alex"}, {"label": "Alex"}])

    def test_ambiguous_unnamed_fields_and_conflicts_fail_closed(self):
        for properties in (prop("", [chip("A")]) * 2,
                           prop("Different property", [chip("A")]),
                           prop("Assignee", ['<span class="user"><span class="user-icon">X</span></span>'])):
            with self.assertRaises(ValueError):
                recover(properties)
        with self.assertRaises(ValueError):
            recover(prop("Assignee", [chip("B")]), values="A")
        with self.assertRaises(ValueError):
            recover(prop("Assignee", [chip("B")]), page=ONE)

    def test_witness_binds_checksum_row_property_and_preserves_unpaired_set(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "rows.jsonl"
            row = {"url": "https://app.notion.com/p/" + PAGE,
                   "Assignee": json.dumps(["user://" + TWO, "user://" + ONE])}
            path.write_text(json.dumps(row) + "\n")
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            witness = PeopleWitness.from_files([(path, digest)])
            with self.assertRaises(ValueError):
                PeopleWitness.from_files([(path, "0" * 64)])
            cell = recover(prop("Assignee", [chip("A"), chip("B")]), witness=witness).columns[0]["cells"][0]
            self.assertEqual(cell["users"], [{"label": "A"}, {"label": "B"}])
            self.assertEqual(cell["witness"], {"source_user_ids": [ONE, TWO], "receipt_sha256": [digest]})
            with self.assertRaises(ValueError):
                recover(prop("Assignee", [chip("A")]), witness=witness)

    def test_singleton_witness_records_source_id_only(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "rows.json"
            path.write_text(json.dumps({TABLE: [{"url": "https://app.notion.com/p/" + PAGE,
                                                  "Assignee": "user://" + TWO}]}))
            witness = PeopleWitness.from_files([(path, hashlib.sha256(path.read_bytes()).hexdigest())])
            cell = recover(prop("Assignee", [chip("A")]), witness=witness).columns[0]["cells"][0]
            self.assertEqual(cell["users"], [{"label": "A", "notion_user_id": TWO}])
            with self.assertRaises(ValueError):
                recover(prop("Assignee", [chip("A", ONE)]), witness=witness)


if __name__ == "__main__":
    unittest.main()
