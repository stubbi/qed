"""Call QED's MCP server or REST API, print the answer, and record the call with its timing."""
import json, sys, time, urllib.request, urllib.error
BASE = open('/tmp/agt/base').read().strip()
LOG = '/tmp/agt/calls.jsonl'

def http(method, path, body=None, headers=None):
    h = {'accept': 'application/json'}
    h.update(headers or {})
    data = None
    if body is not None:
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        h.setdefault('content-type', 'application/json')
    req = urllib.request.Request(BASE + path, data=data, method=method, headers=h)
    t = time.perf_counter()
    try:
        r = urllib.request.urlopen(req)
        status, hdrs, raw = r.status, dict(r.headers), r.read()
    except urllib.error.HTTPError as e:
        status, hdrs, raw = e.code, dict(e.headers), e.read()
    ms = (time.perf_counter() - t) * 1000
    return status, hdrs, raw, ms

def record(kind, what, args, status, ms, size, out):
    with open(LOG, 'a') as f:
        f.write(json.dumps({'kind': kind, 'what': what, 'args': args, 'status': status, 'ms': round(ms, 1), 'bytes': size, 'out': out}, ensure_ascii=False) + '\n')

def mcp(method, params=None, version='2025-06-18'):
    body = {'jsonrpc': '2.0', 'id': 1, 'method': method}
    if params is not None:
        body['params'] = params
    s, h, raw, ms = http('POST', '/mcp', body, {'accept': 'application/json, text/event-stream', 'mcp-protocol-version': version})
    try:
        out = json.loads(raw)
    except Exception:
        out = raw.decode(errors='replace')
    record('mcp', method if method != 'tools/call' else params['name'], params, s, ms, len(raw), out)
    return s, h, out, ms, len(raw)

def call(_tool, **args):
    return mcp("tools/call", {"name": _tool, "arguments": args})

def rest(method, path, body=None, headers=None):
    s, h, raw, ms = http(method, path, body, headers)
    try:
        out = json.loads(raw)
    except Exception:
        out = raw.decode(errors='replace')
    record('rest', method + ' ' + path, body, s, ms, len(raw), out if len(raw) < 200000 else '<large>')
    return s, h, out, ms, len(raw)

if __name__ == '__main__':
    kind = sys.argv[1]
    if kind == 'call':
        args = json.loads(sys.argv[3]) if len(sys.argv) > 3 else {}
        s, h, out, ms, n = mcp('tools/call', {'name': sys.argv[2], 'arguments': args})
    elif kind == 'mcp':
        params = json.loads(sys.argv[3]) if len(sys.argv) > 3 else None
        s, h, out, ms, n = mcp(sys.argv[2], params)
    else:
        body = json.loads(sys.argv[3]) if len(sys.argv) > 3 else None
        s, h, out, ms, n = rest(kind.upper(), sys.argv[2], body)
    print(f'HTTP {s} {ms:.0f} ms {n} bytes', file=sys.stderr)
    print(json.dumps(out, ensure_ascii=False, indent=1) if not isinstance(out, str) else out)
