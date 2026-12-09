"""Recover source date types, precision and ranges from matched Notion row pages."""
from datetime import datetime, timezone
from hashlib import sha256
import json
from urllib.parse import urlsplit
from html.parser import HTMLParser
import re
from zoneinfo import ZoneInfo


class RowDates(HTMLParser):
    def __init__(self):
        super().__init__()
        self.kind = self.tag = self.article_id = None
        self.values = {}
        self.in_time = False

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if tag == 'article':
            if self.article_id is not None:
                raise ValueError('Multiple articles in exported row')
            self.article_id = attrs.get('id', '').replace('-', '').lower()
        if tag == 'tr':
            classes = attrs.get('class', '').split()
            self.kind = next((k for k in ('date', 'created_time', 'last_edited_time')
                              if 'property-row-' + k in classes), None)
            self.name, self.display, self.iso = [], [], None
        if self.kind and tag in ('th', 'td'):
            self.tag = tag
        if self.kind and self.tag == 'td' and tag == 'time':
            if self.iso is not None:
                raise ValueError('Multiple machine date values in one property')
            self.iso = attrs.get('datetime')
            self.in_time = True

    def handle_endtag(self, tag):
        if tag == 'time':
            self.in_time = False
        if tag == self.tag:
            self.tag = None
        if tag == 'tr' and self.kind:
            name = ''.join(self.name).strip()
            if name in self.values:
                raise ValueError('Ambiguous date property label')
            self.values[name] = (self.kind, self.iso, ''.join(self.display).strip())
            self.kind = None

    def handle_data(self, data):
        if self.kind and self.tag == 'th':
            self.name.append(data)
        if self.kind and self.in_time:
            self.display.append(data)


def parse_visible(value):
    for fmt in ('%B %d, %Y %I:%M %p', '%B %d, %Y', '%m/%d/%Y'):
        try:
            return datetime.strptime(value, fmt), '%I' in fmt
        except ValueError:
            pass
    raise ValueError('Unrecognized source date format')


def epoch(value, zone):
    localized = value.replace(tzinfo=zone)
    if value.replace(tzinfo=zone, fold=1).utcoffset() != localized.utcoffset():
        raise ValueError('Source clock falls in a daylight saving gap or overlap')
    if localized.astimezone(timezone.utc).astimezone(zone).replace(tzinfo=None) != value:
        raise ValueError('Unrepresentable local time')
    return int(localized.timestamp())


def date_cell(raw, zone, evidence):
    suffix = re.search(r' \(([A-Z]{2,5})\)$', raw)
    parts = (raw[:suffix.start()] if suffix else raw).split(' → ')
    if len(parts) > 2:
        raise ValueError('Invalid source date range')
    start, include_time = parse_visible(parts[0])
    if suffix and (not include_time or start.replace(tzinfo=zone).tzname() != suffix[1]):
        raise ValueError('Source timezone abbreviation disagrees with selected zone')
    end = None
    if len(parts) == 2:
        end, end_time = parse_visible(parts[1])
        if end_time != include_time:
            raise ValueError('Inconsistent date range')
    if evidence:
        _, iso, visible = evidence
        # CSV and HTML may use different human-readable formats for the same day.
        if not iso or datetime.fromisoformat(iso) != start:
            raise ValueError('HTML and CSV start dates disagree')
        rendered = [parse_visible(v) for v in visible.split(' → ')]
        if rendered != [(start, include_time)] + ([(end, include_time)] if end else []):
            raise ValueError('HTML and CSV date precision or range disagree')
    cell = dict(start=epoch(start, zone), end=epoch(end, zone) if end else None,
                include_time=include_time)
    if not include_time:
        cell['start_day'] = start.date().isoformat()
        if end:
            cell['end_day'] = end.date().isoformat()
    return cell


def timestamp_witnesses(files):
    """Only accept source system timestamps scoped to an exact table and row."""
    result = {}
    for path, digest in files:
        if path.suffix != '.json':
            continue
        raw = path.read_bytes()
        if sha256(raw).hexdigest() != digest:
            raise ValueError('Notion timestamp witness fingerprint mismatch')
        for table_id, records in json.loads(raw).items():
            for record in records:
                url = urlsplit(record['url'])
                if url.scheme != 'https' or url.hostname not in ('app.notion.com', 'notion.so', 'www.notion.so'):
                    raise ValueError('Unexpected source row in timestamp witness')
                row_id = url.path.rstrip('/').split('/')[-1].replace('-', '').lower()
                for field in ('Created time', 'Last edited time'):
                    value = record.get(field)
                    if not isinstance(value, str) or not re.fullmatch(r'\d{4}-\d{2}-\d{2}T.+(?:Z|[+-]\d{2}:\d{2})', value):
                        continue
                    dt = datetime.fromisoformat(value.replace('Z', '+00:00'))
                    key = (table_id, row_id, field)
                    if result.setdefault(key, dt) != dt:
                        raise ValueError('Conflicting system timestamp evidence')
    return result


def build_dates(headers, rows, page_ids, read_html, zone_name, table_id=None, witnesses=None):
    zone = ZoneInfo(zone_name)
    types, evidence = {}, []
    for page_id in page_ids:
        parser = RowDates()
        if page_id:
            parser.feed(read_html(page_id))
            parser.close()
            if parser.article_id != page_id:
                raise ValueError('HTML article identity mismatch')
        for name, (kind, _, _) in parser.values.items():
            if headers.count(name) != 1 or types.setdefault(name, kind) != kind:
                raise ValueError('Date field has ambiguous identity or type')
        evidence.append(parser.values)
    # Some Notion row pages represent databases themselves and omit their own
    # properties. Require independent typed source timestamps for every value
    # before restoring a column that the HTML could not establish.
    if witnesses:
        for index, name in enumerate(headers):
            if name in types or name not in ('Created time', 'Last edited time'):
                continue
            populated = [(row[index], witnesses.get((table_id, pid, name)))
                         for row, pid in zip(rows, page_ids) if row[index]]
            if not populated or any(stamp is None for _, stamp in populated):
                continue
            for value, stamp in populated:
                cell = date_cell(value, zone, None)
                if not cell['include_time'] or cell['start'] != int(stamp.replace(second=0, microsecond=0).timestamp()):
                    raise ValueError('System timestamp and exported clock disagree')
            types[name] = {'Created time': 'created_time', 'Last edited time': 'last_edited_time'}[name]
    columns = []
    for index, name in enumerate(headers):
        if name not in types:
            continue
        cells = []
        for row, values in zip(rows, evidence):
            raw, witness = row[index], values.get(name)
            if not raw and witness and witness[1]:
                # A CSV may omit the property while a verified row page retains its value.
                raw = witness[2]
            cells.append(date_cell(raw, zone, witness) if raw else None)
        columns.append(dict(index=index, name=name, source_type=types[name],
                            timezone=zone_name, cells=cells))
    return columns
