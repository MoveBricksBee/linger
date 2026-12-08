"""Correlate content-free input timing with Chromium's native task slices."""
import collections
import json
import sys
from pathlib import Path

root = Path(__file__).resolve().parent.parent
out = Path(sys.argv[1]) if len(sys.argv)>1 else Path(json.loads((root / '.linger-recon/input-trace-active.json').read_text(encoding='utf-8-sig'))['out'])
trace = json.loads((out / 'trace.json').read_text(encoding='utf-8'))
events = trace['traceEvents']
inputs = json.loads((out / 'input.json').read_text())
started = json.loads((out / 'started.json').read_text())
threads = {}
for e in events:
    if e.get('ph') == 'M' and e.get('name') == 'thread_name':
        threads[(e['pid'], e['tid'])] = e['args']['name']
anchors = [e for e in events if e.get('name') == 'TimeStamp' and e.get('args', {}).get('data', {}).get('message') == 'linger-native-trace-start']
anchor = anchors[0] if anchors else None
main = (anchor['pid'], anchor['tid']) if anchor else next(k for k,v in threads.items() if k[0]==started['target']['pid'] and v=='CrRendererMain')
main_events = [e for e in events if (e.get('pid'), e.get('tid')) == main]
spans = []
stack = []
for e in sorted(main_events, key=lambda e: e.get('ts', 0)):
    if e.get('ph') == 'X' and 'dur' in e:
        spans.append(e)
    elif e.get('ph') == 'B':
        stack.append(e)
    elif e.get('ph') == 'E' and stack:
        begin = stack.pop()
        row = dict(begin, ph='X', dur=e['ts'] - begin['ts'])
        if 'tts' in e and 'tts' in begin:
            row['tdur'] = e['tts'] - begin['tts']
        spans.append(row)

def brief(e):
    info = {'name': e['name'], 'atUs': e['ts'], 'ms': round(e['dur'] / 1000, 3)}
    if 'tdur' in e:
        info['threadCpuMs'] = round(e['tdur'] / 1000, 3)
    data = e.get('args', {}).get('data', {})
    if isinstance(data, dict):
        info['data'] = {key: data[key] for key in ('type', 'functionName', 'scriptName', 'url', 'lineNumber', 'columnNumber') if key in data}
    args = e.get('args', {})
    for key in ('src_file', 'src_func', 'task_priority', 'task_type', 'posted_from'):
        if key in args:
            info[key] = args[key]
    return info

long = sorted((e for e in spans if e['dur'] >= 50000), key=lambda e: e['dur'], reverse=True)
names = collections.defaultdict(lambda: {'count': 0, 'totalMs': 0, 'maxMs': 0})
for e in spans:
    row = names[e['name']]
    row['count'] += 1
    row['totalMs'] += e['dur'] / 1000
    row['maxMs'] = max(row['maxMs'], e['dur'] / 1000)
worst = []
for e in long[:20]:
    children = [c for c in spans if c is not e and c['ts'] >= e['ts'] and c['ts'] + c['dur'] <= e['ts'] + e['dur']]
    worst.append({**brief(e), 'largestChildren': [brief(c) for c in sorted(children, key=lambda c: c['dur'], reverse=True)[:12]]})
correlated = []
for e in sorted(inputs['events'], key=lambda e: e['queueMs'], reverse=True)[:15]:
    if anchor is None:
        break
    delivered = anchor['ts'] + (e['at'] - inputs['anchorPerfMs']) * 1000
    queued = delivered - e['queueMs'] * 1000
    overlapping = [c for c in spans if c['dur'] > 10000 and c['ts'] < delivered and c['ts'] + c['dur'] > queued]
    correlated.append({'type': e['type'], 'composing': e['composing'], 'queueMs': e['queueMs'],
                       'queuedTraceUs': queued, 'deliveredTraceUs': delivered,
                       'tasks': [brief(c) for c in sorted(overlapping, key=lambda c: c['dur'], reverse=True)[:10]]})
result = {'mainThread': {'pid': main[0], 'tid': main[1], 'name': threads.get(main)},
          'clockAnchorPresent': anchor is not None,
          'inputEvents': len(inputs['events']), 'imeEvents': sum(e['type'].startswith('composition') for e in inputs['events']),
          'maxInputQueueMs': max((e['queueMs'] for e in inputs['events']), default=0),
          'mainLongSlices': len(long), 'longestSlices': worst,
          'topNames': sorted((dict(name=k, **v) for k, v in names.items()), key=lambda r: r['totalMs'], reverse=True)[:35],
          'inputCorrelations': correlated,
          'threads': [dict(pid=k[0], tid=k[1], name=v) for k, v in threads.items()]}
(out / 'analysis.json').write_text(json.dumps(result, indent=2), encoding='utf-8')
print(json.dumps({key: result[key] for key in ('mainThread', 'inputEvents', 'imeEvents', 'maxInputQueueMs', 'mainLongSlices')}, indent=2))
print(json.dumps(result['longestSlices'][:5], indent=2))
print(json.dumps(result['inputCorrelations'][:3], indent=2))
