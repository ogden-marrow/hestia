#!/usr/bin/env python3
"""The few parts of GitHub's web and API that Hestia uses, on loopback, for the container test. A repository it is asked
to create becomes a real bare git repository under /srv/github/ada/. Usage: fake-github.py PORT TOKEN"""
import json
import os
import subprocess
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer

PORT, TOKEN = int(sys.argv[1]), sys.argv[2]
ROOT = "/srv/github/ada"
PRIVATE = {}


class Handler(BaseHTTPRequestHandler):
    def reply(self, code, body):
        data = json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def body(self):
        return self.rfile.read(int(self.headers.get("Content-Length") or 0))

    def signed_in(self):
        if self.headers.get("Authorization") == "Bearer " + TOKEN:
            return True
        self.reply(401, {})
        return False

    def do_GET(self):
        if not self.signed_in():
            return
        name = self.path.removeprefix("/repos/ada/")
        if self.path == "/user":
            self.reply(200, {"login": "ada"})
        elif name != self.path and name in PRIVATE:
            self.reply(200, {"private": PRIVATE[name]})
        else:
            self.reply(404, {})

    def do_POST(self):
        data = self.body()
        if self.path == "/login/device/code":
            self.reply(200, {"device_code": "dev-1", "user_code": "ABCD-1234", "verification_uri": "http://127.0.0.1/device",
                             "expires_in": 60, "interval": 1})
        elif self.path == "/login/oauth/access_token":
            self.reply(200, {"access_token": TOKEN})
        elif self.path == "/user/repos" and self.signed_in():
            want = json.loads(data)
            path = os.path.join(ROOT, want["name"] + ".git")
            if os.path.exists(path):
                self.reply(422, {})
                return
            os.makedirs(ROOT, exist_ok=True)
            subprocess.run(["/usr/bin/git", "init", "-q", "--bare", "-b", "main", path], check=True)
            PRIVATE[want["name"]] = want.get("private") is True
            self.reply(201, {})

    def do_PUT(self):
        self.body()
        if self.signed_in():
            self.reply(200, {})


HTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
