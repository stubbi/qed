"""Validate recorded MCP and REST answers against the server's own schemas, and list undeclared fields."""
import json, sys, re
sys.path.insert(0, '/tmp/agt/tools')
from q import http, mcp
import jsonschema
s, h, o, ms, n = mcp('tools/list')
tools = {t['name']: t for t in o['result']['tools']}
calls = [json.loads(l) for l in open('/tmp/agt/calls.jsonl')]

def undeclared(v, schema, path='$'):
    out = []
    if isinstance(v, dict) and isinstance(schema, dict):
        props = schema.get('properties')
        if props is not None:
            for k, x in v.items():
                if k not in props:
                    out.append(f'{path}.{k}')
                else:
                    out += undeclared(x, props[k], f'{path}.{k}')
    elif isinstance(v, list) and isinstance(schema, dict) and isinstance(schema.get('items'), dict):
        for i, x in enumerate(v[:3]):
            out += undeclared(x, schema['items'], f'{path}[]')
    return out

print('== MCP structuredContent against outputSchema')
seen = {}
for c in calls:
    if c['kind'] != 'mcp' or c['what'] not in tools or not isinstance(c['out'], dict) or 'result' not in c['out']:
        continue
    r = c['out']['result']
    if r.get('isError'):
        continue
    sc = r.get('structuredContent')
    schema = tools[c['what']]['outputSchema']
    errs = sorted(set(f"{'/'.join(map(str, e.absolute_path))}: {e.message[:120]}" for e in jsonschema.Draft202012Validator(schema).iter_errors(sc)))
    und = sorted(set(re.sub(r'\[\d+\]', '[]', u) for u in undeclared(sc, schema)))
    key = c['what']
    seen.setdefault(key, [set(), set()])
    seen[key][0].update(errs); seen[key][1].update(und)
for k, (errs, und) in seen.items():
    print(k, '| schema errors:', list(errs)[:6], '| undeclared:', sorted(und)[:25])

print('\n== REST answers against OpenAPI')
s, h, raw, ms = http('GET', '/api/openapi.json')
doc = json.loads(raw)
comps = doc['components']['schemas']
def resolve(x):
    if isinstance(x, dict):
        if '$ref' in x:
            return resolve(comps[x['$ref'].split('/')[-1]])
        return {k: resolve(v) for k, v in x.items()}
    if isinstance(x, list):
        return [resolve(v) for v in x]
    return x
routes = []
for p, ops in doc['paths'].items():
    rx = '^' + re.sub(r'\{[^}]+\}', '[^/?]+', p) + r'(\?.*)?$'
    for m, op in ops.items():
        routes.append((m.upper(), re.compile(rx), p, op))
res = {}
for c in calls:
    if c['kind'] != 'rest' or not isinstance(c['out'], dict):
        continue
    m, path = c['what'].split(' ', 1)
    for mm, rx, p, op in routes:
        if mm == m and rx.match(path):
            resp = op['responses'].get(str(c['status']))
            if not resp or 'content' not in resp or 'application/json' not in resp['content']:
                res.setdefault((m, p, c['status']), [set(), {'no JSON schema for this status'}])
                break
            schema = resolve(resp['content']['application/json']['schema'])
            errs = sorted(set(f"{'/'.join(map(str, e.absolute_path))}: {e.message[:110]}" for e in jsonschema.Draft202012Validator(schema).iter_errors(c['out'])))
            und = undeclared(c['out'], schema)
            r = res.setdefault((m, p, c['status']), [set(), set()])
            r[0].update(re.sub(r'\[\d+\]', '[]', e) for e in errs); r[1].update(re.sub(r'\[\d+\]', '[]', u) for u in und)
            break
for k, (errs, und) in sorted(res.items()):
    print(k, '| schema errors:', sorted(errs)[:8], '| undeclared:', sorted(und)[:25])
