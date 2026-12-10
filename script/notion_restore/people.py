"""Recover ordered display names from an offline Notion HTML export.

Matching a Wiki account would require an independently verified crosswalk from
a stable Notion user ID to an existing Wiki user. A display label or avatar is
never identity evidence. This module has no account or membership interface.
"""

from dataclasses import dataclass
from hashlib import sha256
from html.parser import HTMLParser
import json
from pathlib import Path
import re
from urllib.parse import urlsplit
from uuid import UUID

PEOPLE = {"person", "created_by", "last_edited_by"}
UNNAMED = {
    "person": "Unnamed Notion people",
    "created_by": "Unnamed Notion creator",
    "last_edited_by": "Unnamed Notion last editor",
}


def _id(value):
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-fA-F]{32}|[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}", value):
        raise ValueError("Expected a Notion UUID")
    return UUID(value).hex


def _label(parts):
    return " ".join("".join(parts).split())


class _Properties(HTMLParser):
    """Read chips inside HTML property rows. Avatar initials are decorative."""

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.articles = []
        self.in_article = False
        self.table_depth = 0
        self.properties_depth = None
        self.kind = None
        self.cell = None
        self.header = []
        self.users = []
        self.spans = []
        self.label = []
        self.user_id = None
        self.rows = []

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        classes = (a.get("class") or "").split()
        if tag == "article":
            self.articles.append(_id(a.get("id")))
            self.in_article = True
        if not self.in_article:
            return
        if tag == "table":
            self.table_depth += 1
            if "properties" in classes:
                self.properties_depth = self.table_depth
        if self.properties_depth is None or self.table_depth != self.properties_depth:
            return
        if tag == "tr" and "property-row" in classes:
            types = [k.removeprefix("property-row-") for k in classes if k.startswith("property-row-")]
            if len(types) != 1:
                raise ValueError("Ambiguous Notion property class")
            self.kind = types[0]
            self.header, self.users = [], []
        if self.kind is None:
            return
        if tag in ("th", "td"):
            self.cell = tag
        if tag == "span" and self.cell == "td" and self.kind in PEOPLE:
            if "user" in classes:
                if "user" in self.spans:
                    raise ValueError("Nested Notion user chip")
                self.spans.append("user")
                self.label = []
                ids = {_id(a[key]) for key in ("data-user-id", "data-notion-user-id") if key in a}
                if len(ids) > 1:
                    raise ValueError("Contradictory Notion user IDs")
                self.user_id = next(iter(ids), None)
            else:
                self.spans.append("icon" if "user-icon" in classes else "span")

    def handle_data(self, text):
        if self.cell == "th":
            self.header.append(text)
        elif "user" in self.spans:
            if "icon" not in self.spans:
                self.label.append(text)
        elif self.cell == "td" and self.kind in PEOPLE and text.strip() not in ("", ",", ";"):
            raise ValueError("Unexpected text outside a Notion user chip")

    def handle_endtag(self, tag):
        if tag == "span" and self.spans:
            if self.spans.pop() == "user":
                user = {"label": _label(self.label)}
                if not user["label"]:
                    raise ValueError("Notion user chip has no display label")
                if self.user_id is not None:
                    user["notion_user_id"] = self.user_id
                self.users.append(user)
        if tag in ("th", "td"):
            if self.spans:
                raise ValueError("Incomplete Notion user chip")
            self.cell = None
        if tag == "tr" and self.kind is not None:
            self.rows.append((_label(self.header), self.kind, self.users))
            self.kind = None
        if tag == "table" and self.in_article:
            if self.table_depth == self.properties_depth:
                self.properties_depth = None
            self.table_depth -= 1
        if tag == "article":
            self.in_article = False


class PeopleWitness:
    """Optional offline source evidence from Notion's exported API receipts."""

    def __init__(self):
        self.properties = {}

    @classmethod
    def from_files(cls, files):
        witness = cls()
        for path, expected_sha256 in files:
            path = Path(path)
            raw = path.read_bytes()
            digest = sha256(raw).hexdigest()
            if digest != expected_sha256:
                raise ValueError("Notion people witness SHA-256 mismatch")
            if path.suffix == ".jsonl":
                rows = [json.loads(line) for line in raw.splitlines() if line.strip()]
            elif path.suffix == ".json":
                tables = json.loads(raw)
                rows = [row for records in tables.values() for row in records]
            else:
                raise ValueError("Unsupported Notion people witness format")
            for row in rows:
                url = urlsplit(row["url"])
                if url.scheme != "https" or url.hostname not in {
                    "app.notion.com", "notion.so", "www.notion.so"
                }:
                    raise ValueError("Unrecognized Notion row URL in people witness")
                row_id = _id(url.path.rstrip("/").rsplit("/", 1)[-1])
                for name, value in row.items():
                    if isinstance(value, str) and value.startswith("["):
                        try:
                            value = json.loads(value)
                        except ValueError:
                            continue
                    values = value if isinstance(value, list) else [value]
                    if not values or not all(isinstance(v, str) and v.startswith("user://") for v in values):
                        continue
                    ids = sorted(_id(v[len("user://"):]) for v in values)
                    if len(ids) != len(set(ids)):
                        raise ValueError("Duplicate source user ID in people witness")
                    key = (row_id, name)
                    prior, digests = witness.properties.setdefault(key, (ids, set()))
                    if prior != ids:
                        raise ValueError("Conflicting user identities in offline witnesses")
                    digests.add(digest)
        return witness

    def attach(self, cell, source_name):
        matched = self.properties.get((cell["page_id"], source_name))
        if matched is None:
            return
        ids, digests = matched
        users = cell["users"]
        explicit = {u["notion_user_id"] for u in users if "notion_user_id" in u}
        if len(ids) != len(users) or not explicit.issubset(ids):
            raise ValueError("Notion people witness disagrees with HTML")
        # A single participant in both sources has an unambiguous ID. For
        # multiple chips, preserve the independent set without pairing by order.
        if len(users) == 1:
            users[0]["notion_user_id"] = ids[0]
        cell["witness"] = {"source_user_ids": ids, "receipt_sha256": sorted(digests)}


@dataclass
class PeopleRecovery:
    headers: list
    rows: list
    columns: list

    def as_payload(self):
        return {"columns": self.columns}


def build_people(table_id, headers, rows, row_page_ids, read_html, witness=None):
    """Recover one table using CSV order and its independently proven row IDs.

    read_html(hex_page_id) returns the matching original HTML article as bytes
    or str. The caller verifies the source CSV digest and both exports' tables.
    Recovery is a semantic overlay. Input rows and headers remain unchanged.
    """
    _id(table_id)
    if len(rows) != len(row_page_ids) or any(len(r) != len(headers) for r in rows):
        raise ValueError("People recovery source shape mismatch")
    output_names = list(headers)
    original = {}
    for i, name in enumerate(headers):
        original.setdefault(_label([name]), []).append(i)
    output = [list(row) for row in rows]
    columns = {}
    seen_pages = set()
    schema = {}
    for ordinal, raw_id in enumerate(row_page_ids):
        if raw_id is None:
            continue
        page_id = _id(raw_id)
        if page_id in seen_pages:
            raise ValueError("Repeated Notion row page")
        seen_pages.add(page_id)
        parser = _Properties()
        article = read_html(page_id)
        parser.feed(article.decode("utf-8-sig") if isinstance(article, bytes) else article)
        parser.close()
        if parser.articles != [page_id] or parser.in_article:
            raise ValueError("Notion HTML article identity mismatch")
        seen = set()
        for source_name, kind, users in parser.rows:
            if source_name:
                schema.setdefault(source_name, set()).add(kind)
            if kind not in PEOPLE:
                continue
            key = (source_name, kind)
            if key in seen:
                raise ValueError("Indistinguishable Notion people properties in one row")
            seen.add(key)
            if key not in columns:
                if source_name:
                    candidates = original.get(source_name, [])
                    if len(candidates) != 1 or candidates[0] == 0:
                        raise ValueError("Missing or ambiguous CSV people column")
                    index = candidates[0]
                    name = headers[index]
                else:
                    # The export supplies no original property identity. Use a
                    # separately labelled holding column, never a guessed name.
                    name = UNNAMED[kind]
                    if _label([name]) in {_label([n]) for n in output_names}:
                        raise ValueError("Unnamed Notion people column would collide")
                    index = len(output_names)
                    output_names.append(name)
                    for record in output:
                        record.append("")
                columns[key] = dict(index=index, name=name, append=not source_name,
                                    source_name=source_name, source_type=kind, cells=[])
            col = columns[key]
            if not users:
                continue
            index = col["index"]
            display = ", ".join(u["label"] for u in users)
            if output[ordinal][index] not in ("", display):
                raise ValueError("Notion HTML people conflict with source CSV value")
            output[ordinal][index] = display
            cell = dict(row=ordinal, page_id=page_id, users=users)
            if witness is not None and source_name:
                witness.attach(cell, source_name)
            col["cells"].append(cell)

    for (source_name, _), col in columns.items():
        if source_name:
            if len(schema[source_name]) != 1:
                raise ValueError("Inconsistent Notion property type")
            witnessed = {cell["row"] for cell in col["cells"]}
            if any(r[col["index"]] and i not in witnessed for i, r in enumerate(rows)):
                raise ValueError("Populated CSV people field lacks HTML evidence")
    return PeopleRecovery(output_names, output, sorted(columns.values(), key=lambda c: c["index"]))
