#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""External endpoint judges over real Busbar; no live provider inference or credits.

The independent judge's published mockserver is the controlled upstream. All of
its default suites plus both audio suites are owed, with unchanged assertions.
OpenAI's separate semantic tool-calling suite remains explicitly not-run: this
fixture is not an inference engine. Existing format checks remain independent.
"""
import argparse
from contextlib import contextmanager
import errno
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import http.client
import json
import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import shutil
import threading
import time
import tomllib
import urllib.request

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
# The pinned upstream mock's published model identity, not a live provider call.
FIXTURE_MODEL = 'gpt-4o-mini'


def digest(data): return hashlib.sha256(data).hexdigest()


def download(pin, dest):
    raw = urllib.request.urlopen(pin['repository'].replace('https://github.com/', 'https://codeload.github.com/')
                                 + '/tar.gz/' + pin['commit'], timeout=60).read()
    if digest(raw) != pin['archive_sha256']:
        raise ValueError('external source archive digest mismatch')
    dest.mkdir(parents=True, exist_ok=False)
    with tarfile.open(fileobj=io.BytesIO(raw), mode='r:gz') as archive:
        for item in archive:
            if item.isdir(): continue
            parts = Path(item.name).parts[1:]
            if not item.isfile() or not parts or any(p in ('..', '/') for p in parts):
                raise ValueError('external archive has unsafe entry')
            path = dest.joinpath(*parts)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(archive.extractfile(item).read())
    return digest(raw)


def parse_results(raw, expected, exit_code):
    """Read the external runner's own terminal summary, never infer missing passes."""
    text = raw.decode('utf-8', errors='strict')
    rows = re.findall(r'^  \[(PASS|FAIL)\] ([a-z0-9_]+)(?::.*)?$', text, re.M)
    if len(rows) != len(expected) or len({r[1] for r in rows}) != len(rows) or {r[1] for r in rows} != set(expected):
        raise ValueError('missing, duplicate or unexpected external suite result')
    passed = sum(status == 'PASS' for status, _ in rows)
    summary = re.findall(r'^(\d+) of (\d+) suites passed$', text, re.M)
    if summary != [(str(passed), str(len(expected)))]:
        raise ValueError('external summary disagrees with per-suite results')
    if (exit_code == 0) != (passed == len(expected)):
        raise ValueError('external exit code disagrees with actual assertions')
    return {'expected': len(expected), 'run': len(rows), 'pass': passed,
            'fail': len(rows)-passed, 'skip': 0,
            'suites': {name: status.lower() for status, name in rows},
            'raw_sha256': digest(raw)}


def semantic_dependency(pin, root):
    cases = (root / pin['case_file']).read_bytes()
    roster = [json.loads(line) for line in cases.splitlines() if line.strip()]
    if not roster: raise ValueError('empty OpenAI semantic case roster')
    return {'status': 'not-run', 'commit': pin['commit'], 'case_file_sha256': digest(cases),
            'expected_cases': len(roster), 'api_types': pin['api_types'], 'repetitions': pin['repetitions'],
            'expected': len(roster)*len(pin['api_types'])*pin['repetitions'],
            'run': 0, 'pass': 0, 'fail': 0, 'skip': 0,
            'not_run': len(roster)*len(pin['api_types'])*pin['repetitions'], 'reason': pin['dependency']}


def port():
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0)); return s.getsockname()[1]


def signal_owned_group(child, signum):
    try:
        os.killpg(child.pid, signum)
    except ProcessLookupError:
        pass
    except PermissionError as error:
        # XNU excludes SZOMB members from group signalling and may return EPERM
        # after a shutdown/timeout race leaves only zombies. Never treat a
        # reaped leader alone as proof that denied descendant cleanup is safe.
        # https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/kern_sig.c
        if (sys.platform != 'darwin' or error.errno != errno.EPERM
                or child.poll() is None):
            raise
        table = subprocess.check_output(
            ['/bin/ps', '-axo', 'pgid=,stat='], text=True, timeout=1)
        rows = [line.split() for line in table.splitlines() if line.strip()]
        if not rows:
            raise RuntimeError('cannot establish completed process-group state')
        for row in rows:
            if len(row) != 2 or not row[0].isdigit() or not row[1]:
                raise RuntimeError('cannot parse process-group state')
            if int(row[0]) == child.pid and not row[1].startswith('Z'):
                raise


@contextmanager
def process(argv, log, env):
    with log.open('wb') as out:
        child = subprocess.Popen(argv, stdout=out, stderr=subprocess.STDOUT, env=env, start_new_session=True)
        try: yield child
        finally:
            if child.poll() is None:
                signal_owned_group(child, signal.SIGTERM)
                try: child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    signal_owned_group(child, signal.SIGKILL); child.wait(timeout=5)


def wait_http(url, child):
    for _ in range(400):
        if child.poll() is not None: raise ValueError('fixture process exited before readiness')
        try:
            with urllib.request.urlopen(url, timeout=.2) as r:
                if r.status == 200: return
        except (OSError, urllib.error.HTTPError): pass
        time.sleep(.05)
    raise ValueError('fixture did not become ready')


@contextmanager
def busbar(binary, work, upstream_port, env):
    """The existing audio fixture's product bootstrap, including supported migration."""
    work.mkdir()
    listen, admin = port(), port()
    signing = subprocess.run([str(binary), '--generate-signing-key'], capture_output=True, env=env, check=True).stdout
    (work/'signing.key').write_bytes(signing)
    (work/'providers.yaml').write_text('openai:\n  protocol: openai\n  base_url: "http://127.0.0.1:%d"\n' % upstream_port)
    config = work/'config.yaml'
    config.write_text(f'''listen: "127.0.0.1:{listen}"
admin_listen: "127.0.0.1:{admin}"
advanced:
  allow_destinations: ["127.0.0.1"]
identity-providers:
  admin-tokens:
    module: admin-tokens
    token: {{ env: BUSBAR_ADMIN_TOKEN }}
auth:
  chain: [keys]
  signing_key: {{ file: {json.dumps(str(work/'signing.key'))} }}
  admin_auth: [admin-tokens]
groups:
  conformance:
    limits: [{{ requests: 100000, per: day }}]
providers:
  openai:
    api_key: {{ env: EXTERNAL_FIXTURE_KEY }}
models:
  {FIXTURE_MODEL}:
    provider: openai
pools:
  compatibility:
    members: [{{ model: {FIXTURE_MODEL} }}]
''')
    env = {**env, 'BUSBAR_CONFIG': str(config), 'BUSBAR_PROVIDERS': str(work/'providers.yaml'),
           'BUSBAR_ADMIN_TOKEN': 'external-compatibility-local-admin', 'EXTERNAL_FIXTURE_KEY': 'fixture-only'}
    with (work/'validation.log').open('wb') as log:
        valid = subprocess.run([str(binary), '--validate'], env=env, stdout=log, stderr=log)
        if valid.returncode:
            migrated = subprocess.run([str(binary), '--migrate-config', str(config)], env=env, stdout=subprocess.PIPE, stderr=log, check=True)
            if not migrated.stdout: raise ValueError('empty supported config migration')
            config.write_bytes(migrated.stdout)
            subprocess.run([str(binary), '--validate'], env=env, stdout=log, stderr=log, check=True)
    with process([str(binary)], work/'busbar.log', env) as child:
        wait_http(f'http://127.0.0.1:{listen}/healthz', child)
        request = urllib.request.Request(f'http://127.0.0.1:{admin}/api/v1/admin/keys',
            data=b'{"name":"external-compatibility","group":"conformance"}',
            headers={'Authorization':'Bearer '+env['BUSBAR_ADMIN_TOKEN'], 'Content-Type':'application/json'})
        with urllib.request.urlopen(request, timeout=10) as r: token = json.load(r).get('token')
        if not token: raise ValueError('actual product minted no fixture key')
        yield f'http://127.0.0.1:{listen}/v1', token


@contextmanager
def recording_upstream(directory, upstream_port):
    """Observe actual Busbar upstream I/O without changing the published fixture bytes."""
    directory.mkdir()
    records = []
    lock = threading.Lock()
    class Recorder(BaseHTTPRequestHandler):
        def log_message(self, *a): pass
        def forward(self):
            body = self.rfile.read(int(self.headers.get('Content-Length', '0')))
            if self.headers.get('Transfer-Encoding', '').lower() == 'chunked':
                body = b''
                while True:
                    size = int(self.rfile.readline().split(b';')[0], 16)
                    if not size:
                        self.rfile.readline(); break
                    body += self.rfile.read(size); self.rfile.read(2)
            connection = http.client.HTTPConnection('127.0.0.1', upstream_port, timeout=60)
            headers = {k:v for k,v in self.headers.items() if k.lower() not in
                       ('host','connection','content-length','transfer-encoding')}
            try:
                connection.request(self.command, self.path, body=body, headers=headers)
                response = connection.getresponse(); answer = response.read()
                self.send_response(response.status)
                for key, value in response.getheaders():
                    if key.lower() not in ('content-length','connection','transfer-encoding'):
                        self.send_header(key,value)
                self.send_header('Content-Length',str(len(answer))); self.end_headers()
                self.wfile.write(answer)
                with lock:
                    index = len(records)
                    (directory/f'{index}.request').write_bytes(body)
                    (directory/f'{index}.response').write_bytes(answer)
                    records.append({'method':self.command,'path':self.path,'status':response.status,
                        'request_sha256':digest(body),'response_sha256':digest(answer)})
            finally: connection.close()
        do_GET = forward
        do_POST = forward
    server = ThreadingHTTPServer(('127.0.0.1',0),Recorder)
    thread = threading.Thread(target=server.serve_forever,daemon=True); thread.start()
    try: yield server.server_port, records
    finally:
        server.shutdown(); server.server_close(); thread.join(timeout=5)
        (directory/'index.json').write_text(json.dumps(records,indent=2)+'\n')


def run_judge(binary, url, key, expected, out, name, env):
    argv = [str(binary), '--base-url', url, '--api-key', key, '--model', FIXTURE_MODEL,
            '--responses-model', FIXTURE_MODEL, '--whisper-model', FIXTURE_MODEL,
            '--tts-model', FIXTURE_MODEL, '--suites', ','.join(expected)]
    result = subprocess.run(argv, capture_output=True, env=env, timeout=600)
    raw = result.stdout
    (out/(name+'.stdout')).write_bytes(raw); (out/(name+'.stderr')).write_bytes(result.stderr)
    return parse_results(raw, expected, result.returncode)


def build_environment(environment, workspace):
    # Keep the native runner's short TMPDIR, including for Rust/SQLite fixtures.
    return {**environment, 'GOCACHE':str(workspace/'go-cache'),
            'GOMODCACHE':str(workspace/'go-mod'), 'GOPATH':str(workspace/'go-path'),
            'PYTHONDONTWRITEBYTECODE':'1'}


def upstream_coverage(traffic):
    # The fixture declares an OpenAI Chat upstream. Busbar legitimately converts
    # both Responses ingress checks to Chat; the unmodified external judge tests
    # the Responses replies at the actual ingress URL. Require all six real hops.
    counts = {path: sum(r['method']=='POST' and r['path'].split('?')[0].endswith(path)
                       for r in traffic)
              for path in ('/chat/completions','/audio/transcriptions','/audio/speech')}
    if counts['/chat/completions'] < 4 or any(counts[p] < 1 for p in
            ('/audio/transcriptions','/audio/speech')):
        raise ValueError('actual Busbar traffic did not cover all six declared upstream hops')
    return {'provider_protocol':'openai', 'post_counts':counts,
            'responses_ingress':'translated to the configured Chat upstream; judged at ingress'}


def verify_composition(before, after):
    def others(lock):
        return [p for p in lock['package'] if p['name'] != 'busbar-plane-llm']
    if others(before) != others(after):
        raise ValueError('external subject composition changed unrelated dependency pins')
    plane = [p for p in after['package'] if p['name'] == 'busbar-plane-llm']
    if len(plane) != 1 or 'source' in plane[0]:
        raise ValueError('external subject does not resolve exactly the candidate plane')


def build_subject(checkout, workspace, out, env):
    """Compose the actual candidate for the external judge, independent of the native oracle."""
    host = workspace/'host'
    host.mkdir()
    archive = subprocess.Popen(['git','-C',checkout,'archive','--format=tar','HEAD'],stdout=subprocess.PIPE)
    try:
        with tarfile.open(fileobj=archive.stdout,mode='r|') as source:
            source.extractall(host,filter='data')
    finally:
        archive.stdout.close()
        code = archive.wait()
    if code: raise ValueError('immutable host source archive failed')
    manifest = host/'dist/default/Cargo.toml'
    lock = host/'dist/default/Cargo.lock'
    document = tomllib.loads(manifest.read_text())
    url = document['workspace']['dependencies']['busbar-plane-llm']['git']
    before = tomllib.loads(lock.read_text())
    patch = 'patch.' + json.dumps(url) + '.busbar-plane-llm.path=' + json.dumps(str(REPO/'plane-llm'))
    with (out/'subject-compose.log').open('wb') as log:
        subprocess.run(['cargo','update','--manifest-path',str(manifest),'-p','busbar-plane-llm',
                        '--config',patch],env=env,stdout=log,stderr=log,check=True,timeout=300)
        verify_composition(before,tomllib.loads(lock.read_text()))
        metadata = subprocess.check_output(['cargo','metadata','--locked','--format-version','1',
            '--manifest-path',str(manifest),'--config',patch],env=env,stderr=log,text=True,timeout=300)
    planes = [p for p in json.loads(metadata)['packages'] if p['name']=='busbar-plane-llm']
    if len(planes)!=1 or Path(planes[0]['manifest_path']).resolve()!=(REPO/'plane-llm/Cargo.toml').resolve():
        raise ValueError('compiled subject metadata names another plane source')
    target = workspace/'subject-target'
    with (out/'subject-build.log').open('wb') as log:
        subprocess.run(['cargo','build','--locked','--manifest-path',str(manifest),
            '--bin','busbar','--target-dir',str(target),'--config',patch],
            env={**env,'CARGO_PROFILE_DEV_DEBUG':'0'},stdout=log,stderr=log,check=True,timeout=3600)
    binary = target/'debug/busbar'
    if not binary.is_file(): raise ValueError('actual assembled binary missing')
    return binary, {'assembled_lock_sha256':digest(lock.read_bytes()),
        'host_manifest_sha256':digest(manifest.read_bytes()),
        'candidate_manifest_sha256':digest((REPO/'plane-llm/Cargo.toml').read_bytes()),
        'candidate_resolved':True,'unrelated_dependency_pins_unchanged':True}


def main():
    ap = argparse.ArgumentParser(); ap.add_argument('--out', type=Path, required=True)
    args = ap.parse_args(); out = args.out.resolve(); out.mkdir(parents=True, exist_ok=False)
    pins = json.loads((HERE/'judges.json').read_text())
    result = {'schema': 'busbar.external-endpoint-evaluation/1', 'status': 'fail',
        'scope': 'Published external SDK endpoint criteria through actual Busbar with published controlled upstream; no live provider or certification.',
        'repo': 'GetBusbar/busbar-plane-llm',
        'source': subprocess.check_output(['git','-C',str(REPO),'rev-parse','HEAD'],text=True).strip(),
        'host': os.environ.get('BUSBAR_PIN'), 'judge_pins':pins, 'judges': {}}
    scratch = None
    workspace = None
    try:
        scratch_parent = os.environ.get('CARGO_TARGET_DIR') or os.environ.get('TMPDIR')
        if not scratch_parent:
            raise ValueError('task-owned scratch root required')
        Path(scratch_parent).mkdir(parents=True, exist_ok=True)
        scratch = tempfile.TemporaryDirectory(prefix='external-compat-',dir=scratch_parent)
        workspace = Path(scratch.name)
        checkout = os.environ.get('BUSBAR_CHECKOUT')
        if not checkout or not re.fullmatch('[0-9a-f]{40}', result['host'] or ''):
            raise ValueError('immutable actual host checkout and full revision required')
        if subprocess.check_output(['git','-C',checkout,'rev-parse','HEAD'],text=True).strip() != result['host']:
            raise ValueError('actual host checkout differs from declared revision')
        tester, semantic = workspace/'tester-source', workspace/'openai-source'
        result['source_archives_sha256'] = {'beranekio':download(pins['beranekio'], tester),
            'gpt_oss':download(pins['gpt_oss'], semantic)}
        (out/'judge-pins.json').write_text(json.dumps(pins,indent=2)+'\n')
        shutil.copyfile(semantic/pins['gpt_oss']['case_file'],out/'gpt-oss-cases.jsonl')
        result['judges']['gpt_oss'] = semantic_dependency(pins['gpt_oss'], semantic)
        expected = pins['beranekio']['default_suites'] + pins['beranekio']['additional_requested_suites']
        independent = {'commit':pins['beranekio']['commit'], 'sdk':pins['beranekio']['sdk'],
            'profile':'all upstream default suites + audio_transcriptions + audio_speech; not full API conformance',
            'expected_roster':expected, 'status':'fail'}
        result['judges']['beranekio'] = independent
        source = (tester/'internal/config/config.go').read_text()
        actual = re.search(r'var DefaultSuites = \[\]string\{(.*?)\}', source, re.S)
        if not actual or re.findall(r'"([a-z0-9_]+)"', actual[1]) != pins['beranekio']['default_suites']:
            raise ValueError('pinned upstream default roster disagrees with declared owed cases')
        env = build_environment(os.environ,workspace)
        for name, package in [('tester','./cmd/openai-compatibility-tester'),('mock','./cmd/mockserver')]:
            with (out/('build-'+name+'.log')).open('wb') as log:
                subprocess.run(['go','build','-mod=readonly','-modcacherw','-o',str(workspace/name),package],cwd=tester,env=env,stdout=log,stderr=log,check=True,timeout=600)
        result['judge_binaries_sha256'] = {name:digest((workspace/name).read_bytes()) for name in ('tester','mock')}
        upstream = port()
        with process([str(workspace/'mock'),'-addr',f'127.0.0.1:{upstream}'],out/'upstream.log',env) as child:
            wait_http(f'http://127.0.0.1:{upstream}/v1/models',child)
            control = run_judge(workspace/'tester',f'http://127.0.0.1:{upstream}/v1','fixture-only',expected,out,'control',env)
            independent['control'] = control
            class Broken(BaseHTTPRequestHandler):
                def do_GET(self): self.send_error(404)
                def do_POST(self): self.send_error(404)
                def log_message(self,*a): pass
            negative_server = ThreadingHTTPServer(('127.0.0.1',0),Broken)
            thread = threading.Thread(target=negative_server.serve_forever,daemon=True); thread.start()
            try:
                negative = run_judge(workspace/'tester',f'http://127.0.0.1:{negative_server.server_port}/v1','fixture-only',expected,out,'negative',env)
            finally: negative_server.shutdown(); negative_server.server_close(); thread.join(timeout=5)
            independent['negative_control'] = negative
            if control['pass'] != len(expected) or negative['fail'] != len(expected):
                raise ValueError('published control or deliberately broken negative control did not hold')
            binary, composition = build_subject(checkout,workspace,out,env)
            result['subject_composition'] = composition
            result['binary_sha256'] = digest(binary.read_bytes())
            with recording_upstream(out/'busbar-network',upstream) as (observed_port, traffic):
                with busbar(binary,workspace/'subject',observed_port,env) as (url,key):
                    result['subject_configuration_sha256'] = {name:digest((workspace/'subject'/name).read_bytes())
                        for name in ('config.yaml','providers.yaml')}
                    result['subject_endpoint'] = url
                    subject = run_judge(workspace/'tester',url,key,expected,out,'subject',env)
                    independent['subject'] = subject
            result['upstream_coverage'] = upstream_coverage(traffic)
            result['network_evidence_sha256'] = digest((out/'busbar-network/index.json').read_bytes())
            independent['status'] = 'pass' if subject['pass']==len(expected) else 'fail'
            # Even a successful independent proxy profile cannot satisfy unrun vendor semantics.
            result['status'] = 'not-run' if subject['pass']==len(expected) else 'fail'
    except Exception as error:
        result['reason'] = (f'{type(error).__name__}: external process failed; see stage logs'
                            if isinstance(error,(subprocess.CalledProcessError,subprocess.TimeoutExpired))
                            else f'{type(error).__name__}: {error}')
    finally:
        try:
            if workspace is not None and (workspace/'subject').is_dir():
                for path in (workspace/'subject').glob('*.log'):
                    shutil.copyfile(path,out/('subject-'+path.name))
        except OSError as error:
            result.update(status='fail',reason=f'evidence log preservation failed: {type(error).__name__}')
        try:
            if scratch is not None:
                scratch.cleanup()
        except OSError as error:
            result.update(status='fail',reason=f'disposable workspace cleanup failed: {type(error).__name__}')
        (out/'evaluation.json').write_text(json.dumps(result,indent=2)+'\n')
    return 0 if result['status']=='pass' else 1


if __name__ == '__main__': raise SystemExit(main())
