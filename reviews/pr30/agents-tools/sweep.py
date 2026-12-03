"""Fetch every public read over REST, the site and MCP, and report any private identifier or name."""
import json, sys, re, urllib.parse as u
sys.path.insert(0, '/tmp/agt/tools')
from q import http, mcp, call
ids = [l.split() for l in open('/tmp/agt/private-ids.txt') if l.strip()]
needles = {v: k for k, v in ids if k != 'att'}
needles.update({'hiddenlab': 'source/project name', 'secret_hidden_lemma': 'private theorem name', 'local-hiddenlab': 'private slug'})
DEMO = 'local-demo-939fc67cf7a9'
VID = open('/tmp/agt/vid').read().strip()
PRIV_VID = [v for k, v in ids if k == 'verification'][0]
PRIV_RUN = [v for k, v in ids if k == 'run'][0]
paths = ['/', '/index.md', '/p', '/p/' + DEMO, '/p/' + DEMO + '.md', '/p/' + DEMO + '/feed.xml', '/s', '/s/hiddenlab', '/s/demo', '/f', '/search?q=Demo', '/search?q=secret', '/search?mode=statement&q=' + u.quote('theorem x (n : Nat) : n + 1 + 1 = n + 2'),
         '/log', '/log/1', '/log/2', '/log/3', '/data', '/data/theorems.jsonl', '/data/log.jsonl', '/sitemap.xml', '/sitemaps/pages.xml', '/sitemaps/theorems-1.xml', '/feed.xml', '/llms.txt', '/status',
         '/api/v1/theorems', '/api/v1/theorems?q=Demo', '/api/v1/theorems?q=secret_hidden_lemma', '/api/v1/theorems?q=hidden', '/api/v1/projects', '/api/v1/projects/' + DEMO, '/api/v1/sources', '/api/v1/sources/hiddenlab', '/api/v1/fields',
         '/api/v1/log/head', '/api/v1/log/entries', '/api/v1/log/entries/2', '/api/v1/status', '/api/v1/verifications/' + VID,
         '/api/v1/statements/find?statement=' + u.quote('theorem x (n : Nat) : n + 1 + 1 = n + 2'),
         '/api/v1/statements/find?statement_sha256=' + [v for k, v in ids if k == 'stmt'][0],
         '/api/v1/theorems/' + DEMO + '/' + u.quote("Demo.add_comm'"), '/t/' + DEMO + '/' + u.quote("Demo.add_comm'"), '/t/' + DEMO + '/' + u.quote("Demo.add_comm'") + '.md',
         '/badge/local-hiddenlab-03e0ed4d5731/Demo.secret_hidden_lemma.svg', '/og/p/local-hiddenlab-03e0ed4d5731.png',
         '/api/v1/verifications/' + PRIV_VID, '/v/' + PRIV_VID, '/v/' + PRIV_RUN, '/api/v1/verifications/' + PRIV_RUN, '/api/v1/verifications/' + PRIV_VID + '/steps/1/log', '/v/' + PRIV_VID + '/steps/1/log.txt',
         '/p/local-hiddenlab-03e0ed4d5731', '/t/local-hiddenlab-03e0ed4d5731/Demo.secret_hidden_lemma', '/api/v1/projects/local-hiddenlab-03e0ed4d5731',
         '/api/v1/theorems?project=local-hiddenlab-03e0ed4d5731', '/api/v1/theorems?project=local-hiddenlab']
leaks = []
for p in paths:
    s, h, raw, ms = http('GET', p, headers={'accept': '*/*'})
    t = raw.decode(errors='replace')
    hits = [f'{needles[n]}={n[:20]}' for n in needles if n in t]
    print(f'{s} {ms:6.0f} ms {len(raw):7d} B {p[:90]} {"LEAK " + str(hits) if hits else ""}')
    if hits: leaks.append((p, hits))
# MCP reads
mcalls = [('search_theorems', {}), ('search_theorems', {'query': 'secret'}), ('search_theorems', {'query': 'Demo.secret_hidden_lemma'}), ('search_theorems', {'query': 'n + 1 + 1 = n + 2'}),
          ('find_statement', {'statement': 'theorem x (n : Nat) : n + 1 + 1 = n + 2'}), ('find_statement', {'statement_sha256': [v for k, v in ids if k == 'stmt'][0]}),
          ('get_theorem', {'project': 'local-hiddenlab-03e0ed4d5731', 'name': 'Demo.secret_hidden_lemma'}), ('get_theorem', {'project': DEMO, 'name': 'Demo.secret_hidden_lemma'}),
          ('list_project_theorems', {'project': 'local-hiddenlab-03e0ed4d5731'}), ('get_verification', {'id': PRIV_VID}), ('get_verification', {'id': PRIV_RUN}), ('get_step_log', {'id': PRIV_VID, 'step': 1}),
          ('get_log_head', {}), ('list_sources', {}), ('get_verification', {'id': VID})]
for name, args in mcalls:
    s, h, o, ms, n = call(name, **args)
    t = json.dumps(o, ensure_ascii=False)
    hits = [f'{needles[k]}={k[:20]}' for k in needles if k in t]
    print(f'MCP {name} {json.dumps(args)[:70]} {ms:.0f} ms {n} B {"LEAK " + str(hits) if hits else ""}')
    if hits: leaks.append((name, hits))
for m, params in [('resources/list', {}), ('resources/templates/list', {}), ('resources/read', {'uri': open('/tmp/agt/base').read().strip() + '/t/local-hiddenlab-03e0ed4d5731/Demo.secret_hidden_lemma'})]:
    s, h, o, ms, n = mcp(m, params)
    t = json.dumps(o, ensure_ascii=False)
    hits = [f'{needles[k]}={k[:20]}' for k in needles if k in t]
    print(f'MCP {m} {ms:.0f} ms {n} B {"LEAK " + str(hits) if hits else ""}', t[:200] if 'read' in m else '')
    if hits: leaks.append((m, hits))
print('LEAKS', leaks)
