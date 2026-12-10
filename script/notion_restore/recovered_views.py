"""Apply only original Notion view rules corroborated by the scoped receipts."""
from collections import defaultdict
import json
import re

from view_witness import archive_scopes, load_view_witness, match_notices


def schema_for(match, receipt):
    sources = [json.loads(s) for s in re.findall(
        r'<data-source-state>\s*(.*?)\s*</data-source-state>', receipt['text'], re.S)]
    matched = [s['schema'] for s in sources if s['url'] == match['config']['dataSourceUrl']]
    if len(matched) != 1:
        raise ValueError('Expected one verified schema for the original view')
    return matched[0]


def compile_filter(rule, schema):
    field, operand = rule['property'], rule.get('value')
    kind, op = rule['propertyType'], rule['operator']
    prop = schema.get(field, {})
    if not operand or (isinstance(operand, dict) and 'value' not in operand) or (
            isinstance(operand, list) and all(isinstance(x, dict) and 'value' not in x for x in operand)):
        descriptors = operand if isinstance(operand, list) else [operand]
        if all(x is None or (isinstance(x, dict) and x.get('type') in ('exact', 'is_group', 'is_option'))
               for x in descriptors):
            return None, 'Original view receipt returned no concrete operand'
        return None, 'Original view uses an unsupported operand descriptor'
    if kind != prop.get('type'):
        return None, 'Original filter and property schema do not agree'
    if kind == 'relation':
        return None, 'Confirmed relation predicate; the imported grid has no equivalent relation filter'
    if (kind, op) in {('select', 'enum_is'), ('multi_select', 'enum_contains')}:
        if not isinstance(operand, dict) or operand.get('type') != 'exact':
            return None, 'Select operand is not an exact source option'
        names = [operand['value']]
        allowed = [o['name'] for o in prop.get('options', [])]
    elif (kind, op) == ('status', 'status_is'):
        names = []
        groups = prop.get('groups', {})
        allowed = [o['name'] for options in groups.values() for o in options]
        for item in operand if isinstance(operand, list) else [operand]:
            if not isinstance(item, dict) or not isinstance(item.get('value'), str):
                return None, 'Status operand is incomplete'
            if item.get('type') == 'is_option':
                names.append(item['value'])
            elif item.get('type') == 'is_group':
                key = re.sub(r'[- ]', '_', item['value']).lower()
                if not groups.get(key):
                    return None, 'Status group lacks verified member options'
                names.extend(o['name'] for o in groups[key])
            else:
                return None, 'Status operand is not an exact option or group'
    else:
        return None, 'No equivalent Wiki predicate for this source operator'
    if not names or any(not isinstance(n, str) or allowed.count(n) != 1 for n in names):
        return None, 'Filter operand is missing or ambiguous in the source schema'
    if any(not isinstance(label, str) or not label or label != label.strip() or ',' in label
           for label in allowed):
        return None, 'A source option cannot round-trip through the Wiki CSV select format'
    labels = list(dict.fromkeys(names))
    operator = 'select_contains_any' if kind == 'multi_select' else 'select_is_any'
    return dict(field=field, operator=operator, values=labels, hydrate_values=labels), None


def write_verified_fields(notice, source, schema):
    config = source['config']
    # Keep the full original expression intact even where the native filter
    # evaluator cannot express the Notion operation.
    selection = {k: config[k] for k in ('name', 'type', 'simpleFilters', 'advancedFilter', 'sorts', 'subitemFilterScope') if k in config}
    notice['live_source'] = {k: v for k, v in source.items() if k not in ('key', 'config')}
    notice['live_source']['definition'] = selection
    if config.get('advancedFilter'):
        for item in notice['conditions']:
            if item['kind'] == 'filter':
                item['reason'] = 'Original grouped expression retained; cannot represent it as flat Wiki filters'
        return []
    by_field = defaultdict(list)
    for clause in config.get('simpleFilters', []):
        rule = clause['filter']
        if rule.get('type') != 'property':
            # No partial filters from an untranslatable compound expression.
            return []
        by_field[rule['property']].append(rule)
    native = []
    complete = True
    for item in notice['conditions']:
        if item['kind'] != 'filter':
            continue
        candidates = by_field[item['field']]
        if len(candidates) != 1:
            item['reason'] = 'Could not bind an individual source predicate'
            complete = False
            continue
        rule, = candidates
        item['live_filter'] = rule
        translated, why = compile_filter(rule, schema)
        if why:
            item['reason'] = why
            complete = False
        else:
            item['reason'] = 'Confirmed predicate retained; another clause prevented activation'
            native.append(translated)
    if native and (source.get('subitem_scope_variance') or config.get('subitemFilterScope') not in
                   (None, 'parents_and_subitems')):
        for item in notice['conditions']:
            if item['kind'] == 'filter':
                item['reason'] = 'Original subitem visibility cannot be reproduced in the flat grid'
        return []
    if complete:
        for item in notice['conditions']:
            if item['kind'] == 'filter':
                item.pop('reason', None)
        return native
    return []


def apply_view_witness(raw_views, review, html_zip, witness_file):
    receipts, direct = load_view_witness(*witness_file)
    notices = [n for n in review['notices'] if any(c.get('reason') for c in n['conditions'])]
    matches, unresolved = match_notices(notices, archive_scopes(html_zip, notices), receipts, direct)
    for notice in notices:
        key = notice['key']
        if key not in matches:
            findings = unresolved[key]
            notice['live_source'] = {k: v for k, v in findings.items() if k != 'key'}
            # Disagreement on one condition does not discard independent
            # evidence for other properties. Such a view remains inactive.
            alternatives = findings.get('conflicting_definitions', {})
            for item in notice['conditions']:
                if not item.get('reason'):
                    continue
                item['reason'] = findings['reason']
                if item['kind'] != 'filter' or not alternatives:
                    continue
                same = []
                for view in alternatives.values():
                    semantics = view['semantics']
                    candidates = [r for r in semantics['simpleFilters'] if r.get('property') == item['field']]
                    if semantics.get('advancedFilter') or len(candidates) != 1:
                        break
                    same.append(candidates[0])
                if len(same) == len(alternatives) and all(r == same[0] for r in same):
                    item['live_filter'] = same[0]
                    item['reason'] = 'Shared predicate retained; surrounding candidate views disagree'
            continue
        source = matches[key]
        filters = write_verified_fields(notice, source, schema_for(source, receipts[source['table_id']]))
        if not filters:
            continue
        # Sorts with unbound fields never become active just because a filter matched.
        if any(c.get('reason') for c in notice['conditions'] if c['kind'] == 'sort'):
            for item in notice['conditions']:
                if item['kind'] == 'filter':
                    item['reason'] = 'Confirmed filter retained; view sort field unresolved'
            continue
        specs = raw_views.setdefault(notice['path'], [])
        spec = next((v for v in specs if v['key'] == key), None)
        if spec is None:
            spec = dict(key=key, conditions=[])
            specs.append(spec)
        spec.update(name=source['config'].get('name') or f'Exported view {len(specs)}', filters=filters)
        notice['restored_as'] = spec['name']
