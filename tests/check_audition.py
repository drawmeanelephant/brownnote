#!/usr/bin/env python3
"""Fixture coverage for the local pedal audition report."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
TOOL = ROOT / 'scripts' / 'audition.py'


def fixture(path, revision):
    data = {'schema_version': 1, 'effects': [
        {'name': 'Changed', 'always_runs': False, 'pots': [{'name': 'Gain', 'default': 40 if revision == 1 else 50}]},
        {'name': 'Broken', 'always_runs': False, 'pots': [{'name': 'Mode', 'default': 0}] if revision == 1 else []},
        {'name': 'Overflow', 'always_runs': False, 'pots': [{'name': 'Level', 'default': 0}]},
        {'name': 'System', 'always_runs': True, 'pots': []}]}
    path.write_text(json.dumps(data)); path.with_suffix('.rev').write_text(str(revision))
    path.chmod(0o755)


def main():
    with tempfile.TemporaryDirectory() as td:
        temp = Path(td); cli = temp / 'cli'
        cli.write_text('''#!/usr/bin/env python3
import json,sys,pathlib
bench=pathlib.Path(sys.argv[sys.argv.index('--bench')+1])
rev=int(bench.with_suffix('.rev').read_text())
doc=json.loads(bench.read_text())
if '--list' in sys.argv: print(json.dumps(doc)); raise SystemExit
if 'Broken' in sys.argv: print('broken fixture', file=sys.stderr); raise SystemExit(7)
if 'Overflow' in sys.argv:
    while True: sys.stdout.buffer.write(b'x' * 65536); sys.stdout.buffer.flush()
d=sys.stdin.buffer.read()
if rev == 2 and len(d)>44: d=d[:44]+bytes((x+1)%256 for x in d[44:])
d=d[:4]+bytes([255])*4+d[8:40]+bytes([255])*4+d[44:]
sys.stdout.buffer.write(d)
'''); cli.chmod(0o755)
        first, second = temp / 'bench1', temp / 'bench2'
        fixture(first, 1); fixture(second, 2)
        out = temp / 'out'
        p = subprocess.run([sys.executable, str(TOOL), '--cli', str(cli), '--bench', str(first),
                            '--compare-bench', str(second), '--out', str(out)], capture_output=True, text=True)
        assert p.returncode == 0, p.stderr
        doc = json.loads((out / 'report.json').read_text())
        assert [e['name'] for e in doc['benches'][0]['effects']] == ['Changed', 'Broken', 'Overflow']
        assert doc['benches'][0]['effects'][1]['wet']['error'].startswith('exit 7')
        assert doc['benches'][0]['effects'][2]['wet']['error'] == 'stdout exceeded 8388608 bytes'
        assert doc['benches'][0]['effects'][0]['wet']['rms'] != doc['benches'][1]['effects'][0]['wet']['rms']
        comp = doc['benches'][2]['comparison']
        assert comp['settings_changed'] == ['Broken', 'Changed'] and len(comp['render_failures']) == 4
        assert comp['unsupported_settings'] == ['Broken:Mode']
        assert comp['audio_changed'] == ['Changed']
        assert doc['dry']['tail_seconds'] == 0
        assert doc['benches'][1]['effects'][0]['wet']['tail_seconds'] == 2
        page = (out / 'listen.html').read_text()
        assert 'autoplay' not in page and page.count('<audio') == 3
        missing = subprocess.run([sys.executable, str(TOOL), '--cli', str(cli), '--bench', str(temp/'missing'),
                                  '--out', str(temp/'skip')], capture_output=True, text=True)
        assert missing.returncode == 0 and 'SKIP' in missing.stderr
    print('audition fixtures passed')


if __name__ == '__main__': main()
