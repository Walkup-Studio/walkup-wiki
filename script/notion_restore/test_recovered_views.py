import unittest

from recovered_views import compile_filter, write_verified_fields


def status(*values):
    return {
        'type': 'property', 'property': 'Status', 'operator': 'status_is',
        'propertyType': 'status', 'value': list(values),
    }


def group(name):
    return {'type': 'is_group', 'value': name}


SCHEMA = {'Status': {'type': 'status', 'groups': {
    'to_do': [{'name': 'Inbox'}],
    'in_progress': [{'name': 'Started'}, {'name': 'Paused'}],
}}}


class RecoveredViews(unittest.TestCase):
    def test_groups_use_all_schema_options_including_options_without_current_rows(self):
        native, why = compile_filter(status(group('To-do'), group('In progress')), SCHEMA)
        self.assertIsNone(why)
        self.assertEqual(native, {
            'field': 'Status', 'operator': 'select_is_any',
            'values': ['Inbox', 'Started', 'Paused'], 'hydrate_values': ['Inbox', 'Started', 'Paused'],
        })

    def test_unknown_groups_and_ambiguous_option_labels_remain_inactive(self):
        self.assertIsNone(compile_filter(status(group('Later')), SCHEMA)[0])
        ambiguous = {'Status': {'type': 'status', 'groups': {
            'to_do': [{'name': 'Open'}], 'in_progress': [{'name': 'Open'}],
        }}}
        self.assertIsNone(compile_filter(status(group('To-do')), ambiguous)[0])

    def test_exact_multi_select_and_unset_operand(self):
        rule = {'type': 'property', 'property': 'Label', 'propertyType': 'multi_select',
                'operator': 'enum_contains', 'value': {'type': 'exact', 'value': 'Red'}}
        schema = {'Label': {'type': 'multi_select', 'options': [{'name': 'Red'}]}}
        self.assertEqual(compile_filter(rule, schema)[0]['operator'], 'select_contains_any')
        rule['value'] = {'type': 'exact'}
        self.assertIsNone(compile_filter(rule, schema)[0])

    def test_unfiltered_option_with_comma_can_make_csv_select_values_ambiguous(self):
        rule = {'type': 'property', 'property': 'Label', 'propertyType': 'multi_select',
                'operator': 'enum_contains', 'value': {'type': 'exact', 'value': 'Red'}}
        schema = {'Label': {'type': 'multi_select', 'options': [
            {'name': 'Red'}, {'name': 'Green'}, {'name': 'Green, Red'},
        ]}}
        native, why = compile_filter(rule, schema)
        self.assertIsNone(native)
        self.assertIn('cannot round-trip', why)

    def test_preserve_relation_and_withhold_otherwise_valid_partial_filter(self):
        relation = {'type': 'property', 'property': 'Project', 'propertyType': 'relation',
                    'operator': 'relation_contains', 'value': [{'type': 'exact', 'value': 'page-1'}]}
        rules = [status(group('To-do')), relation]
        source = {'config': {'simpleFilters': [{'filter': r} for r in rules]}}
        notice = {'conditions': [{'kind': 'filter', 'field': r['property'], 'reason': 'unresolved'} for r in rules]}
        self.assertEqual(write_verified_fields(notice, source, {**SCHEMA, 'Project': {'type': 'relation'}}), [])
        self.assertIn('another clause', notice['conditions'][0]['reason'])
        self.assertEqual(notice['conditions'][1]['live_filter'], relation)
        self.assertEqual(notice['live_source']['definition'], source['config'])

    def test_subitem_scope_disagreement_prevents_activating_a_flat_filter(self):
        source = {'config': {'simpleFilters': [{'filter': status(group('To-do'))}]},
                  'subitem_scope_variance': {'view-A': None, 'view-B': 'parents_and_subitems'}}
        notice = {'conditions': [{'kind': 'filter', 'field': 'Status'}]}
        self.assertEqual(write_verified_fields(notice, source, SCHEMA), [])
        self.assertIn('subitem', notice['conditions'][0]['reason'])
