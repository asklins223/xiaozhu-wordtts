//! 测试用的本机推理运行时替身：按 llama-server 的 HTTP 协议返回固定结果。

use std::fs;
use std::path::Path;

use anyhow::Result;

pub(super) const STUB_RUNTIME: &str = r#"#!/usr/bin/env python3
import json, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

args = sys.argv[1:]
def flag(name):
    return args[args.index(name) + 1]

port = int(flag('--port'))
with open(flag('--api-key-file')) as stream:
    key = stream.read().strip()
slot = 'translation' if '--jinja' in args else 'decision'
with Path(__file__).with_name(f'{slot}-launches.log').open('a') as launches:
    launches.write('started\n')

LETTERS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ'
TOKEN_IDS = {letter: 357 + index * 17 for index, letter in enumerate(LETTERS)}

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, body):
        data = json.dumps(body).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == '/health':
            self.reply({'status': 'ok'})
        else:
            self.send_response(404)
            self.end_headers()

    def do_POST(self):
        length = int(self.headers.get('Content-Length', '0'))
        payload = json.loads(self.rfile.read(length) or b'{}')
        if self.path == '/tokenize':
            letter = payload.get('content', '').strip()[:1]
            self.reply({'tokens': [TOKEN_IDS.get(letter, 1)]})
            return
        if self.path == '/completion':
            # 判定模型总是选“待确认”，两种选项顺序下结论一致且置信度足够高。
            lines = payload['prompt'].split('【可用候选】\n', 1)[1].split('\n\n', 1)[0].splitlines()
            letters = [line[0] for line in lines]
            abstain = next(line[0] for line in lines if '待确认' in line)
            assert payload['post_sampling_probs'] and payload['samplers'] == ['top_k']
            assert payload['top_k'] == len(letters)
            assert {item[0] for item in payload['logit_bias']} == {TOKEN_IDS[letter] for letter in letters}
            assert len({item[1] for item in payload['logit_bias']}) == 1
            top = [{'id': TOKEN_IDS[letter], 'token': letter,
                    'prob': 0.99 if letter == abstain else 0.01 / (len(letters) - 1)}
                   for letter in letters]
            self.reply({'completion_probabilities': [{'top_probs': top}]})
            return
        prompt = payload.get('messages', [{}])[-1].get('content', '')
        if '翻译成简体中文' in prompt:
            content = '小桥的故事'
        else:
            content = 'A Little Bridge'
        self.reply({'choices': [{'finish_reason': 'stop',
                                 'message': {'content': content}}]})

HTTPServer(('127.0.0.1', port), Handler).serve_forever()
"#;

#[cfg(unix)]
pub(super) fn install(data_dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let directory = data_dir.join("runtime").join("llama-b13005");
    fs::create_dir_all(&directory)?;
    let executable = directory.join("llama-server");
    fs::write(&executable, STUB_RUNTIME)?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
    Ok(())
}
