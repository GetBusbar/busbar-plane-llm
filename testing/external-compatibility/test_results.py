# SPDX-License-Identifier: Apache-2.0
"""Targeted adapter tests only; upstream execution belongs to protected CI."""
import importlib.util
import json
from pathlib import Path
import tempfile
import threading
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import unittest

spec = importlib.util.spec_from_file_location('external', Path(__file__).with_name('run.py'))
a = importlib.util.module_from_spec(spec); spec.loader.exec_module(a)

class ResultTests(unittest.TestCase):
    def test_translated_responses_still_require_all_six_actual_upstream_hops(self):
        traffic=[{'method':'POST','path':'/v1/chat/completions'} for _ in range(4)]
        traffic += [{'method':'POST','path':'/v1/audio/transcriptions'},
                    {'method':'POST','path':'/v1/audio/speech'}]
        self.assertEqual(a.upstream_coverage(traffic)['post_counts']['/chat/completions'],4)
        for i in range(len(traffic)):
            with self.subTest(missing=i),self.assertRaises(ValueError):
                a.upstream_coverage(traffic[:i]+traffic[i+1:])

    def test_subject_composition_preserves_other_pins_and_requires_candidate(self):
        pinned={'name':'busbar-plane-llm','version':'1.6.0','source':'git+https://example/plane#old'}
        path={'name':'busbar-plane-llm','version':'1.6.0'}
        other={'name':'retained','version':'1.0.0','checksum':'original'}
        before={'package':[pinned,other]}
        a.verify_composition(before,{'package':[path,other]})
        for packages in ([pinned,other],[path,{**other,'version':'2.0.0'}],[path,path,other],[other]):
            with self.subTest(packages=packages),self.assertRaises(ValueError):
                a.verify_composition(before,{'package':packages})

    def test_disposable_build_paths_keep_native_short_tmpdir(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp)
            original={'TMPDIR':'/short/native-tmp','CARGO_TARGET_DIR':str(root)}
            with tempfile.TemporaryDirectory(prefix='external-compat-',dir=root) as scratch:
                workspace=Path(scratch)
                env=a.build_environment(original,workspace)
                self.assertEqual(env['TMPDIR'],'/short/native-tmp')
                for key in ('GOCACHE','GOMODCACHE','GOPATH'):
                    self.assertTrue(Path(env[key]).is_relative_to(workspace))
                    Path(env[key]).mkdir()
                    (Path(env[key])/'disposable').write_text('cache')
            self.assertFalse(workspace.exists())
            self.assertEqual(list(root.iterdir()),[])

    def test_complete_named_external_results(self):
        raw = b'==> progress\n2 of 2 suites passed\n  [PASS] first\n  [PASS] second\n'
        self.assertEqual(a.parse_results(raw,['first','second'],0)['pass'],2)

    def test_empty_partial_duplicate_unexpected_and_contradictory_never_pass(self):
        for raw,rc in [(b'',0),(b'1 of 1 suites passed\n  [PASS] first\n',0),
            (b'2 of 2 suites passed\n  [PASS] first\n  [PASS] first\n',0),
            (b'2 of 2 suites passed\n  [PASS] first\n  [PASS] other\n',0),
            (b'2 of 2 suites passed\n  [PASS] first\n  [FAIL] second: broken\n',0),
            (b'2 of 2 suites passed\n  [PASS] first\n  [PASS] second\n',1)]:
            with self.subTest(raw=raw),self.assertRaises(ValueError): a.parse_results(raw,['first','second'],rc)

    def test_failed_assertions_survive(self):
        result=a.parse_results(b'1 of 2 suites passed\n  [PASS] first\n  [FAIL] second: bad\n',['first','second'],1)
        self.assertEqual(result['fail'],1)
        self.assertEqual(result['suites']['second'],'fail')

    def test_network_recorder_preserves_fixture_bytes(self):
        class Fixture(BaseHTTPRequestHandler):
            def do_POST(self):
                body=self.rfile.read(int(self.headers['Content-Length']))
                self.send_response(200);self.end_headers();self.wfile.write(body)
            def log_message(self,*a): pass
        server=ThreadingHTTPServer(('127.0.0.1',0),Fixture)
        thread=threading.Thread(target=server.serve_forever,daemon=True);thread.start()
        try:
            with tempfile.TemporaryDirectory() as tmp:
                directory=Path(tmp)/'network'
                with a.recording_upstream(directory,server.server_port) as (port,records):
                    request=urllib.request.Request(f'http://127.0.0.1:{port}/v1/responses',data=b'\x00fixture\xff')
                    with urllib.request.urlopen(request,timeout=3) as response:
                        self.assertEqual(response.read(),b'\x00fixture\xff')
                self.assertEqual(len(records),1)
                self.assertEqual((directory/'0.request').read_bytes(),b'\x00fixture\xff')
                self.assertEqual((directory/'0.response').read_bytes(),b'\x00fixture\xff')
                self.assertEqual(records[0]['request_sha256'],a.digest(b'\x00fixture\xff'))
        finally:
            server.shutdown();server.server_close();thread.join(timeout=3)

    def test_semantic_model_dependency_cannot_turn_green(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp);(root/'cases.jsonl').write_text('{"tool":"one"}\n{"tool":"two"}\n')
            result=a.semantic_dependency({'case_file':'cases.jsonl','api_types':['chat','responses'],
                'repetitions':5,'dependency':'genuine model required','commit':'a'*40},root)
            self.assertEqual(result['expected'],20)
            self.assertEqual(result['status'],'not-run')
            self.assertEqual(result['run'],0)
            self.assertEqual(result['skip'],0)
            self.assertEqual(result['not_run'],20)

if __name__=='__main__':unittest.main()
