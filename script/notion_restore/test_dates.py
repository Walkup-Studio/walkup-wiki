import unittest
from datetime import datetime, timezone
from zoneinfo import ZoneInfo

from dates import build_dates, date_cell


class DateRestorationTests(unittest.TestCase):
    def test_exported_offset_precision_and_dst_checks(self):
        ny = ZoneInfo('America/New_York')
        summer = date_cell('July 3, 2025 11:30 AM (EDT)', ny,
                           ('date', '2025-07-03T11:30', 'July 3, 2025 11:30 AM'))
        self.assertEqual(summer, dict(start=int(datetime(2025, 7, 3, 15, 30, tzinfo=timezone.utc).timestamp()),
                                      end=None, include_time=True))
        for invalid in ['July 3, 2025 11:30 AM (EST)', 'November 2, 2025 1:30 AM',
                        'March 9, 2025 2:30 AM']:
            with self.assertRaises(ValueError):
                date_cell(invalid, ny, None)

    def test_html_date_identity_and_ranges(self):
        rid = 'a' * 32
        value = 'October 30, 2020 → October 3, 2020'
        page = (f'<article id="{rid}"><table><tr class="property-row property-row-date">'
                f'<th>Date</th><td><time datetime="2020-10-30">{value}</time></td>'
                '</tr></table></article>')
        col, = build_dates(['Title', 'Date'], [['Row', value], ['Empty', '']], [rid, None],
                           lambda _: page, 'America/New_York')
        self.assertIsNone(col['cells'][1])
        first = col['cells'][0]
        self.assertFalse(first['include_time'])
        self.assertEqual((first['start_day'], first['end_day']), ('2020-10-30', '2020-10-03'))
        self.assertGreater(first['start'], first['end'])
        with self.assertRaisesRegex(ValueError, 'identity'):
            build_dates(['Title', 'Date'], [['Row', value]], ['b' * 32], lambda _: page, 'UTC')
        with self.assertRaisesRegex(ValueError, 'disagree'):
            build_dates(['Title', 'Date'], [['Row', 'October 29, 2020']], [rid], lambda _: page, 'UTC')
