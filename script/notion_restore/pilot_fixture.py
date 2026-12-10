"""Build a synthetic paired-export fixture through the normal Notion preparer."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from zipfile import ZipFile, ZIP_DEFLATED


TABLE = 'b0000000000000000000000000000001'
SOURCE = 'b0000000000000000000000000000002'
VIEW = 'b0000000000000000000000000000003'
PERSON = 'b0000000000000000000000000000031'
ROWS = (
    ('Copper Beacon', 'b0000000000000000000000000000011'),
    ('Silver Beacon', 'b0000000000000000000000000000012'),
    ('Ivory Beacon', 'b0000000000000000000000000000013'),
)
CSV_NAME = f'Beacon Trials {TABLE}_all.csv'
DATE = 'April 3, 2031'
CSV = (f'Name,Stage,Observer,Visit date\nCopper Beacon,Open,,"{DATE}"\n'
       'Silver Beacon,Closed,,\nIvory Beacon,Open,,\n').encode()


def write_exports(markdown, html):
    row_map = {'version': 1, 'tables': [{
        'notion_id': TABLE, 'csv_sha256': sha256(CSV).hexdigest(),
        'row_pages': [row_id for _, row_id in ROWS],
    }]}
    with ZipFile(markdown, 'w', ZIP_DEFLATED) as md, ZipFile(html, 'w', ZIP_DEFLATED) as companion:
        md.writestr(CSV_NAME, CSV)
        md.writestr('walkup-notion-row-map.json', json.dumps(row_map))
        companion.writestr(CSV_NAME, CSV)
        companion.writestr(f'Beacon Trials {TABLE}.html', f"""
<article id="{TABLE}"><div class="page-body"><a href="{CSV_NAME}">Beacon Trials</a>
<div><b>Metadata: Filters &amp; Sorts</b><table>
<tr><th>Property name</th><th>Type</th><th>Condition</th></tr>
<tr><td>Stage</td><td>Filter</td><td></td></tr>
<tr><td>Name</td><td>Sort</td><td>Descending</td></tr>
</table></div></div></article>""")
        for name, row_id in ROWS:
            path = f'Beacon Trials/{name} {row_id}'
            md.writestr(path + '.md', f'# {name}\n\nA synthetic pilot observation.\n')
            properties = ''
            if row_id == ROWS[0][1]:
                properties = f"""
<tr class="property-row property-row-person"><th>Observer</th>
<td><span class="user">Quill Pilot</span></td></tr>
<tr class="property-row property-row-date"><th>Visit date</th>
<td><time datetime="2031-04-03">{DATE}</time></td></tr>"""
            companion.writestr(path + '.html', f'<article id="{row_id}"><table class="properties">'
                               f'{properties}</table></article>')


def view_receipt():
    url = 'collection://' + SOURCE
    config = {
        'dataSourceUrl': url, 'type': 'table', 'name': 'Open Beacons',
        'simpleFilters': [{'id': 'stage-choice', 'filter': {
            'type': 'property', 'property': 'Stage', 'propertyType': 'select',
            'operator': 'enum_is', 'value': {'type': 'exact', 'value': 'Open'},
        }}],
        'sorts': [{'property': 'Name', 'direction': 'descending'}],
    }
    schema = {'url': url, 'schema': {'Stage': {
        'type': 'select', 'options': [{'name': 'Open'}, {'name': 'Closed'}],
    }}}
    view = f'<view url="view://{VIEW}">{json.dumps(config)}</view>'
    table = (f'<database url="https://app.notion.com/p/{TABLE}"><data-sources>'
             f'<data-source url="{url}"><data-source-state>{json.dumps(schema)}</data-source-state>'
             f'</data-source></data-sources><views>{view}</views></database>')
    return {'version': 1, 'databases': {TABLE: {
        'id': TABLE, 'metadata': {'type': 'database'}, 'text': table,
    }}, 'views': {VIEW: {'id': 'view://' + VIEW, 'metadata': {'type': 'view'}, 'text': view}}}


def create_fixture(output):
    with TemporaryDirectory(prefix='wiki-notion-pilot-') as tmp:
        root = Path(tmp)
        markdown, html = root / 'markdown.zip', root / 'html.zip'
        write_exports(markdown, html)
        people, views = root / 'people.json', root / 'views.json'
        people.write_text(json.dumps({TABLE: [{
            'url': 'https://app.notion.com/p/' + ROWS[0][1], 'Observer': 'user://' + PERSON,
        }]}), encoding='utf-8')
        views.write_text(json.dumps(view_receipt()), encoding='utf-8')
        subprocess.run([
            sys.executable, str(Path(__file__).with_name('prepare.py')), str(markdown), str(html),
            str(output), '--source-timezone', 'America/New_York', '--review', str(root / 'review.json'),
            '--source-witness', str(people), sha256(people.read_bytes()).hexdigest(),
            '--view-witness', str(views), sha256(views.read_bytes()).hexdigest(),
        ], check=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path)
    create_fixture(parser.parse_args().output)
