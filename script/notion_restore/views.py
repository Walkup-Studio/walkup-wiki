"""Recover saved database sorts with explicit Notion archive evidence."""

from collections import Counter, defaultdict
import csv
from dataclasses import dataclass, field
from html.parser import HTMLParser
from io import StringIO
import posixpath
import re
from urllib.parse import unquote, urlsplit
from zipfile import ZipFile


_NOTION_ID = re.compile(r"([0-9a-f]{32}|[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})$", re.I)
_VOID = set("area base br col embed hr img input link meta param source track wbr".split())
_HEADER = ("Property name", "Type", "Condition")


@dataclass
class _Node:
    tag: str
    attrs: dict
    parent: "_Node | None" = None
    parts: list = field(default_factory=list)

    def has_class(self, name):
        return name in (self.attrs.get("class") or "").split()

    def nearest(self, predicate):
        item = self
        while item is not None and not predicate(item):
            item = item.parent
        return item

    def nodes(self):
        yield self
        for part in self.parts:
            if isinstance(part, _Node):
                yield from part.nodes()

    def text(self):
        return "".join(part.text() if isinstance(part, _Node) else part for part in self.parts)


class _Tree(HTMLParser):
    def __init__(self, text):
        super().__init__()
        self.root = self.current = _Node("root", {})
        self.feed(text)
        self.close()

    def handle_starttag(self, tag, attrs):
        node = _Node(tag, dict(attrs), self.current)
        self.current.parts.append(node)
        if tag not in _VOID:
            self.current = node

    def handle_startendtag(self, tag, attrs):
        self.current.parts.append(_Node(tag, dict(attrs), self.current))

    def handle_endtag(self, tag):
        node = self.current.nearest(lambda item: item.tag == tag)
        if node is not None and node.parent is not None:
            self.current = node.parent

    def handle_data(self, data):
        self.current.parts.append(data)


def _members(archive, suffix):
    files = [info for info in archive.infolist() if not info.is_dir()]
    roots = {info.filename.partition("/")[0] for info in files}
    wrapped = len(roots) == 1 and next(iter(roots)).startswith("Export-")
    result = {}
    for info in files:
        name = info.filename.split("/", 1)[-1] if wrapped else info.filename
        if name.lower().endswith(suffix):
            if name in result:
                raise ValueError("Duplicate archive member in view restoration input")
            result[name] = info
    return result


def _notion_id(path):
    stem = posixpath.splitext(posixpath.basename(path))[0].removesuffix("_all")
    match = _NOTION_ID.search(stem)
    return match[1].lower().replace("-", "") if match else None


def _local_target(page, href):
    try:
        url = urlsplit(href or "")
        relative = unquote(url.path, errors="strict")
    except ValueError:
        return None
    if url.scheme or url.netloc or url.query or url.fragment:
        return None
    if not relative or relative.startswith("/") or "\\" in relative or any(ord(c) < 32 for c in relative):
        return None
    target = posixpath.normpath(posixpath.join(posixpath.dirname(page), relative))
    if target in (".", "..") or target.startswith("../"):
        return None
    return target


def _collection(node):
    return node.nearest(lambda item: item.has_class("collection-content"))


def _bind(page, scope, collection, tables):
    candidates = {}
    for node in scope.nodes():
        if node.tag != "a" or _collection(node) is not collection:
            continue
        path = _local_target(page, node.attrs.get("href"))
        if path is None:
            continue
        if collection is None and (_notion_id(page) is None or _notion_id(path) != _notion_id(page)):
            continue
        if path in tables:
            candidates[path] = "exact CSV anchor"
        elif collection is not None and path.lower().endswith(".html"):
            sibling = path[:-len(".html")] + "_all.csv"
            if sibling in tables and _notion_id(path) is not None and sibling not in candidates:
                candidates[sibling] = "exact HTML anchor and matching full CSV path"
    if len(candidates) == 1:
        return next(iter(candidates.items()))
    return None, "no exact archive database anchor" if not candidates else "conflicting archive database anchors"


def _notice_rows(panel):
    rows = []
    for table in (node for node in panel.nodes() if node.tag == "table"):
        matrix = []
        for node in table.nodes():
            if node.tag == "tr" and node.nearest(lambda item: item.tag == "table") is table:
                matrix.append(tuple(part.text().strip() for part in node.parts if isinstance(part, _Node) and part.tag in ("th", "td")))
        if matrix and matrix[0] == _HEADER:
            rows.extend(matrix[1:])
    return rows


def restore_views(markdown_zip, html_zip):
    """Return native view specifications and a private report of exported rules.

    The specs are keyed by the exact full CSV path inside the Markdown export.
    An empty filter condition establishes only the field name. Its actual
    predicate remains unresolved and any accompanying sort is labeled accordingly.
    """
    views = defaultdict(list)
    notices = []
    with ZipFile(markdown_zip) as markdown, ZipFile(html_zip) as companion:
        tables = {
            name: Counter(next(csv.reader(StringIO(markdown.read(member).decode("utf-8-sig"))), []))
            for name, member in _members(markdown, ".csv").items()
            if name.endswith("_all.csv")
        }
        for page, member in sorted(_members(companion, ".html").items()):
            tree = _Tree(companion.read(member).decode("utf-8-sig"))
            body = next((node for node in tree.root.nodes() if node.has_class("page-body")), None)
            if body is None:
                continue
            ordinal = 0
            for node in body.nodes():
                if node.tag != "b" or " ".join(node.text().lower().split()) != "metadata: filters & sorts":
                    continue
                rules = _notice_rows(node.parent)
                if not rules:
                    continue
                ordinal += 1
                collection = _collection(node)
                table, evidence = _bind(page, collection or body, collection, tables)
                key = f"{page}:{ordinal}"
                report = {"key": key, "path": table, "binding": evidence, "conditions": []}
                notices.append(report)
                sorts = []
                skipped_filter = skipped_sort = False
                for rule in rules:
                    if len(rule) != 3:
                        report["conditions"].append({"exported": rule, "reason": "malformed export condition row"})
                        skipped_filter = skipped_sort = True
                        continue
                    property_name, kind, condition = rule
                    item = {"field": property_name, "kind": kind.lower(), "condition": condition}
                    report["conditions"].append(item)
                    if kind == "Filter":
                        item["reason"] = "export omits filter operator and operand" if not condition else "exported filter expression has no supported unambiguous mapping"
                        skipped_filter = True
                    elif kind != "Sort":
                        item["reason"] = "unknown export condition type"
                        skipped_filter = True
                    elif table is None:
                        item["reason"] = evidence
                        skipped_sort = True
                    elif tables[table][property_name] != 1:
                        item["reason"] = "sort field does not match exactly one imported CSV header"
                        skipped_sort = True
                    elif condition not in ("Ascending", "Descending"):
                        item["reason"] = "export omits or does not specify a supported sort direction"
                        skipped_sort = True
                    else:
                        sorts.append(item.copy())
                if sorts:
                    name = f"Exported view {len(views[table]) + 1}"
                    if skipped_filter:
                        name += " (sort only, filters unavailable)" if not skipped_sort else " (partial sort, filters unavailable)"
                    elif skipped_sort:
                        name += " (partial sort)"
                    report["restored_as"] = name
                    views[table].append({"key": key, "name": name, "conditions": sorts})
    return dict(views), {"notices": notices}
