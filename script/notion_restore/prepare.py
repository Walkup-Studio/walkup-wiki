"""Prepare a separate local Wiki import archive from matched Markdown/CSV and HTML exports."""
import argparse
from collections import Counter, defaultdict
import csv
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import tempfile
from zipfile import ZipFile, ZIP_DEFLATED

from dates import build_dates, timestamp_witnesses

NAME = 'walkup-notion-properties.json'


def members(archive):
    names = [s for s in archive.namelist() if not s.endswith('/')]
    if len(set(names)) != len(names):
        raise ValueError('Ambiguous duplicate ZIP member')
    return names


def by_id(names, suffix):
    result = {}
    for name in names:
        if not name.endswith(suffix):
            continue
        match = re.search(r' ([0-9a-fA-F]{32})' + re.escape(suffix) + r'$', name)
        if not match or match[1].lower() in result:
            raise ValueError('Missing or duplicate source page identity')
        result[match[1].lower()] = name
    return result


def records(data):
    return list(csv.reader(io.StringIO(data.decode('utf-8-sig'), newline='')))


def build(prepared, companion, zone_name, witness_files=(), view_witness=None):
    from people import build_people, PeopleWitness
    witness = PeopleWitness.from_files(witness_files) if witness_files else None
    from views import restore_views
    views, review = restore_views(prepared, companion)
    if view_witness:
        from recovered_views import apply_view_witness
        apply_view_witness(views, review, companion, view_witness)
    archived_rules = defaultdict(list)
    for notice in review["notices"]:
        if notice["path"]:
            archived_rules[notice["path"]].append(notice)
    clocks = timestamp_witnesses(witness_files)
    tables = []
    with ZipFile(prepared) as md, ZipFile(companion) as html:
        names, html_names = members(md), members(html)
        rowmaps = [n for n in names if PurePosixPath(n).name == 'walkup-notion-row-map.json']
        if len(rowmaps) != 1:
            raise ValueError('Expected exactly one verified row manifest')
        prefix = rowmaps[0][:-len('walkup-notion-row-map.json')]
        if any(not n.startswith(prefix) for n in names) or prefix + NAME in names:
            raise ValueError('Unexpected archive root or existing property overlay')
        source_tables = by_id(names, '_all.csv')
        html_tables = by_id(html_names, '_all.csv')
        html_pages = by_id(html_names, '.html')
        maps = json.loads(md.read(rowmaps[0]))
        ids = [t['notion_id'] for t in maps['tables']]
        if maps['version'] != 1 or len(set(ids)) != len(ids) or set(ids) != source_tables.keys() or set(ids) != html_tables.keys():
            raise ValueError('The two exports and row manifest must cover the same tables')
        for entry in maps['tables']:
            tid = entry['notion_id']
            path = source_tables[tid]
            body = md.read(path)
            if hashlib.sha256(body).hexdigest() != entry['csv_sha256']:
                raise ValueError('CSV fingerprint differs from verified row manifest')
            headers, *rows = records(body)
            peer_header, *peer_rows = records(html.read(html_tables[tid]))
            if headers != peer_header or Counter(map(tuple, rows)) != Counter(map(tuple, peer_rows)):
                raise ValueError('HTML companion CSV content differs')
            page_ids = entry['row_pages']
            if len(rows) != len(page_ids):
                raise ValueError('Row identity count differs')
            def read_html(page_id):
                return html.read(html_pages[page_id]).decode('utf-8-sig')
            dates = build_dates(headers, rows, page_ids, read_html, zone_name, tid, clocks)
            people = build_people(tid, headers, rows, page_ids, read_html, witness=witness).as_payload()
            rules = views.pop(path[len(prefix):], [])
            exported = archived_rules.pop(path[len(prefix):], [])
            if exported or rules or dates or people['columns']:
                tables.append(dict(**entry, dates=dates, people=people, views=rules, exported_rules=exported))
        if views or archived_rules:
            raise ValueError('View metadata has unmatched table paths')
    return prefix, dict(version=1, tables=tables), review


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('prepared_export', type=Path, help='Markdown/CSV ZIP with its verified row map')
    parser.add_argument('html_export', type=Path)
    parser.add_argument('output', type=Path)
    parser.add_argument('--source-timezone', required=True, help='IANA zone used by this Notion export')
    parser.add_argument('--review', required=True, type=Path)
    parser.add_argument('--source-witness', '--people-witness', dest='people_witness', action='append', nargs=2, metavar=('FILE', 'SHA256'),
                        default=[], help='Offline Notion property evidence pinned by digest')
    parser.add_argument('--view-witness', nargs=2, metavar=('FILE', 'SHA256'),
                        help='Pinned read-only Notion database and saved-view receipts')
    args = parser.parse_args()
    if args.review.exists() or args.output.exists() or args.output.resolve() == args.review.resolve():
        parser.error('Choose fresh output and review paths')
    prefix, data, review = build(args.prepared_export, args.html_export, args.source_timezone,
                                 [(Path(p), sha) for p, sha in args.people_witness],
                                 (Path(args.view_witness[0]), args.view_witness[1]) if args.view_witness else None)
    # Publish each complete file without replacing an existing destination.
    with tempfile.NamedTemporaryFile(dir=args.output.parent) as archive:
        with args.prepared_export.open('rb') as src:
            shutil.copyfileobj(src, archive)
        archive.flush()
        with ZipFile(archive.name, 'a', compression=ZIP_DEFLATED) as z:
            z.writestr(prefix + NAME, json.dumps(data, ensure_ascii=False, separators=(',', ':')))
        with tempfile.NamedTemporaryFile(dir=args.review.parent) as notes:
            notes.write(json.dumps(review, indent=2, ensure_ascii=False).encode())
            notes.flush()
            os.link(notes.name, args.review)
            try:
                os.link(archive.name, args.output)
            except OSError:
                args.review.unlink()
                raise


if __name__ == '__main__':
    main()
