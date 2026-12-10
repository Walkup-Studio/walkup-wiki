"""Bind an exported filter/sort notice to a scoped read-only Notion receipt.

A collection-content ID identifies a database *container*, not a saved view.
The CSV database and the owning notice container can have distinct view lists.
Use an exact archived rule signature for an independently fetched view or
retain only the semantics shared by all corroborating candidates.
"""
from collections import Counter
import hashlib
import os
from pathlib import Path
import json
import re
from urllib.parse import urlsplit
from zipfile import ZipFile

try:
    from .views import _Tree, _collection, _members, _notice_rows, _notion_id
except ImportError:
    from views import _Tree, _collection, _members, _notice_rows, _notion_id


class Unresolved(ValueError):
    pass


def _id(value):
    if not isinstance(value, str) or not re.fullmatch(
        r"[0-9a-f]{32}|[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}", value, re.I
    ):
        raise Unresolved("invalid Notion identity")
    return value.replace("-", "").lower()


def _uri_id(value, scheme):
    if not isinstance(value, str) or not value.startswith(scheme + "://"):
        raise Unresolved("unexpected Notion identity URI")
    return _id(value.partition("://")[2])


def archive_scopes(html_zip, notices):
    """Compute exact container and CSV table identities for restore_views notices."""
    scopes = {}
    wanted = {n["key"]: n for n in notices}
    pages = {key.rsplit(":", 1)[0] for key in wanted}
    with ZipFile(html_zip) as archive:
        files = _members(archive, ".html")
        for page in sorted(pages):
            tree = _Tree(archive.read(files[page]).decode("utf-8-sig"))
            articles = [n for n in tree.root.nodes() if n.tag == "article"]
            if len(articles) != 1 or _id(articles[0].attrs.get("id")) != _notion_id(page):
                raise ValueError("Archived article does not match the page identity")
            body = next(n for n in articles[0].nodes() if n.has_class("page-body"))
            index = 0
            for n in body.nodes():
                if (n.tag != "b" or " ".join(n.text().lower().split()) != "metadata: filters & sorts"
                        or not _notice_rows(n.parent)):
                    continue
                index += 1
                key = f"{page}:{index}"
                if key in wanted:
                    container = _collection(n) or articles[0]
                    scopes[key] = {
                        "container_id": _id(container.attrs.get("id")),
                        "table": _notion_id(wanted[key]["path"]) if wanted[key]["path"] else None,
                    }
    if set(scopes) != set(wanted):
        raise ValueError("Archived notice could not be found in its original article")
    return scopes


def _digest(receipt):
    return hashlib.sha256(json.dumps(receipt, ensure_ascii=False, sort_keys=True,
                                     separators=(",", ":")).encode()).hexdigest()


def _read_views(body):
    result = {}
    for url, payload in re.findall(r'<view\s+url="([^"]+)"\s*>(.*?)</view>', body, re.S):
        identity = _uri_id(url, "view")
        if identity in result:
            raise Unresolved("repeated view identity in source receipt")
        config = json.loads(payload)
        if not isinstance(config, dict):
            raise Unresolved("invalid view configuration")
        result[identity] = config
    return result


def _database(receipt, identity):
    if not receipt or receipt.get("metadata", {}).get("type") != "database":
        raise Unresolved("original database container inaccessible")
    if _id(receipt.get("id")) != identity:
        raise Unresolved("database receipt identity mismatch")
    text = receipt.get("text", "")
    root = re.search(r'<database\s+url="([^"]+)"[^>]*>', text)
    if not root:
        raise Unresolved("missing database identity")
    url = urlsplit(root[1])
    if (url.scheme != "https" or url.hostname not in {"app.notion.com", "www.notion.so", "notion.so"}
            or _id(url.path.rstrip("/").split("/")[-1]) != identity):
        raise Unresolved("database URL identity mismatch")
    collections = {_uri_id(url, "collection") for url in
                   re.findall(r'<data-source\s+url="([^"]+)"[^>]*>', text)}
    section = re.search(r"<views>(.*?)</views>", text, re.S)
    return collections, _read_views(section[1]) if section else {}


def _direct(receipt, vid):
    if not receipt or receipt.get("metadata", {}).get("type") != "view":
        raise Unresolved("matching view unavailable for direct verification")
    if _uri_id(receipt.get("id"), "view") != vid:
        raise Unresolved("direct view receipt identity mismatch")
    values = _read_views(receipt.get("text", ""))
    if set(values) != {vid}:
        raise Unresolved("direct view content identity mismatch")
    return values[vid]


def _filters(node):
    if not isinstance(node, dict):
        raise Unresolved("invalid source filter")
    if node.get("type") == "group" and isinstance(node.get("filters"), list):
        return [field for f in node["filters"] for field in _filters(f)]
    if (node.get("type") == "property"
            and all(isinstance(node.get(k), str) and node[k] for k in ("property", "propertyType", "operator"))):
        return [node["property"]]
    raise Unresolved("unrecognized source filter expression")


def _signature(view):
    filter_entries, sort_entries = view.get("simpleFilters", []), view.get("sorts", [])
    if not isinstance(filter_entries, list) or not isinstance(sort_entries, list):
        raise Unresolved("unrecognized source filter or sort container")
    if any(("filter" in k.lower() or "sort" in k.lower())
           and k not in {"simpleFilters", "advancedFilter", "sorts", "subitemFilterScope"} for k in view):
        raise Unresolved("source view contains an unrecognized filter or sort setting")
    filters = [field for f in filter_entries for field in _filters(f["filter"])]
    if view.get("advancedFilter"):
        filters.extend(_filters(view["advancedFilter"]))
    sorts = []
    for entry in sort_entries:
        if (not isinstance(entry, dict) or not isinstance(entry.get("property"), str)
                or entry.get("direction") not in ("ascending", "descending")):
            raise Unresolved("unrecognized source sort")
        sorts.append((entry["property"], entry["direction"]))
    return Counter(filters), sorts


def _semantics(view):
    # Filter IDs identify UI condition entries. They do not change the
    # predicate. Keep full operand payloads, AND/OR nesting, and sort order.
    return {
        "dataSourceUrl": view["dataSourceUrl"],
        "simpleFilters": [f["filter"] for f in view.get("simpleFilters", [])],
        "advancedFilter": view.get("advancedFilter"),
        "sorts": view.get("sorts", []),
        "subitemFilterScope": view.get("subitemFilterScope"),
    }


def _same_view(container_config, direct_config):
    return (container_config.get("name") == direct_config.get("name")
            and container_config.get("type") == direct_config.get("type")
            and _semantics(container_config) == _semantics(direct_config))


def _common_config(configs):
    first = configs[0]
    # Preserve the original filter representation expected by downstream
    # consumers. Only include view names and layouts that every witness shares.
    shared = {"dataSourceUrl": first["dataSourceUrl"]}
    for key in ("simpleFilters", "advancedFilter", "sorts"):
        if key in first:
            shared[key] = first[key]
    for key in ("name", "type", "subitemFilterScope"):
        if key in first and all(v.get(key) == first[key] for v in configs):
            shared[key] = first[key]
    return shared


def _rules(notice):
    filters, sorts = [], []
    for row in notice["conditions"]:
        if row.get("kind") == "filter" and row.get("condition") == "":
            filters.append(row["field"])
        elif row.get("kind") == "sort" and row.get("condition") in {"Ascending", "Descending"}:
            sorts.append((row["field"], row["condition"].lower()))
        else:
            raise Unresolved("unrecognized archived rule")
    return Counter(filters), sorts


def _scope(value):
    if "container_id" in value:
        return _id(value["container_id"]), _id(value["table"])
    for tag, cls, key in value["ancestors"]:
        if tag == "article" or "collection-content" in (cls or "").split():
            return _id(key), _id(value["table"])
    raise Unresolved("notice has no identified original container")


def match_notices(notices, scopes, receipts, view_receipts=None):
    """Return dicts keyed by archive notice key for matches and unresolved records.

    A match carries view_id, container_id, table_id, data_source_id, config and
    receipt digests. Supplying view_receipts requires independent content agreement.
    """
    matched, review = {}, {}
    if len({n["key"] for n in notices}) != len(notices):
        raise ValueError("Repeated archived view notice key")
    for notice in notices:
        key = notice["key"]
        item = {"key": key}
        try:
            if not notice.get("path"):
                raise Unresolved("no unique imported table anchor")
            container, table = _scope(scopes[key])
            item.update(container_id=container, table_id=table)
            if table != _notion_id(notice["path"]):
                raise Unresolved("CSV database identity differs from scoped record")
            sources, candidates = _database(receipts.get(container), container)
            db_sources, _ = _database(receipts.get(table), table)
            if len(db_sources) > 1:
                raise Unresolved("CSV table does not identify a unique backing data source")
            if not sources & db_sources:
                raise Unresolved("notice container and CSV table lack shared data source")
            expected = _rules(notice)
            possible = []
            for vid, config in candidates.items():
                if _uri_id(config.get("dataSourceUrl"), "collection") not in sources & db_sources:
                    continue
                if _signature(config) == expected:
                    possible.append(vid)
            item["candidate_view_ids"] = sorted(possible)
            if not possible:
                raise Unresolved("no original view matches all archived rules")
            hashes = {"container": _digest(receipts[container]), "table": _digest(receipts[table])}
            configs = [candidates[v] for v in possible]
            if view_receipts is not None:
                hashes["views"] = {}
                for position, vid in enumerate(possible):
                    direct = _direct(view_receipts.get(vid), vid)
                    if not _same_view(configs[position], direct):
                        raise Unresolved("direct view rules or identity differ from container view")
                    configs[position] = direct
                    hashes["views"][vid] = _digest(view_receipts[vid])
            item["receipt_sha256"] = hashes
            if len(possible) == 1:
                item["identification"] = "unique scoped view"
                item["view_id"] = possible[0]
                config = configs[0]
            else:
                definitions = [_semantics(config) for config in configs]
                # The same property predicates can be corroborated across
                # layouts even when their treatment of subitems differs. Keep
                # the individual settings for review and withhold activation.
                subitem_scopes = {vid: config.get("subitemFilterScope")
                                  for vid, config in zip(possible, configs)}
                if len(set(subitem_scopes.values())) > 1:
                    item["subitem_scope_variance"] = subitem_scopes
                expressions = [{k: value for k, value in definition.items() if k != "subitemFilterScope"}
                               for definition in definitions]
                if any(config != expressions[0] for config in expressions[1:]):
                    item["conflicting_definitions"] = {
                        vid: {"name": source.get("name"), "type": source.get("type"),
                              "semantics": _semantics(source)}
                        for vid, source in zip(possible, configs)
                    }
                    raise Unresolved("candidate views have different predicates or sorts")
                item["identification"] = "identical rules across scoped views"
                item["view_id"] = None
                config = _common_config(configs)
            item.update(data_source_id=_uri_id(config["dataSourceUrl"], "collection"), config=config)
            matched[key] = item
        except (ValueError, KeyError, TypeError) as err:
            item["reason"] = str(err) if isinstance(err, Unresolved) else "missing or invalid receipt data"
            review[key] = item
    return matched, review


def receipt_bundle(folder, scopes):
    """Build a private bundle from exact container and explicit view fetch records."""
    directory = Path(folder)
    databases = {}
    views = {}
    for identity in sorted({ident for scope in scopes.values() for ident in _scope(scope)}):
        path = directory / f"{identity}.json"
        if not path.is_file():
            continue
        source = json.loads(path.read_bytes())
        databases[identity] = source
        try:
            _, candidates = _database(source, identity)
        except Unresolved:
            continue
        for vid in candidates:
            vpath = directory / f"view-{vid}.json"
            if vid not in views and vpath.is_file():
                views[vid] = json.loads(vpath.read_bytes())
    return {"version": 1, "databases": databases, "views": views}


def load_view_witness(path, expected_sha256):
    """Load private corroborating receipts only after checking their digest."""
    raw = Path(path).read_bytes()
    if not re.fullmatch("[a-f0-9]{64}", expected_sha256) or hashlib.sha256(raw).hexdigest() != expected_sha256:
        raise ValueError("Notion view witness digest mismatch")
    bundle = json.loads(raw)
    if (set(bundle) != {"version", "databases", "views"} or bundle["version"] != 1
            or not all(isinstance(bundle[name], dict) for name in ("databases", "views"))):
        raise ValueError("Unexpected Notion view witness format")
    return bundle["databases"], bundle["views"]


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description="Bundle scoped, previously fetched Notion view receipts for offline rehearsal.")
    parser.add_argument("html_zip", type=Path)
    parser.add_argument("notice_report", type=Path, help="Export notice report produced by restore_views")
    parser.add_argument("receipt_directory", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    export_notices = json.loads(args.notice_report.read_bytes())["notices"]
    bundle = receipt_bundle(args.receipt_directory, archive_scopes(args.html_zip, export_notices))
    data = json.dumps(bundle, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode()
    # The receipt bundle can contain private source configuration and page metadata.
    fd = os.open(args.output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "wb") as out:
        out.write(data)
    print(hashlib.sha256(data).hexdigest())
