#!/usr/bin/env python3
"""Provision a throwaway Stalwart (recovery mode) for the mail live tests: domain example.test,
users alice/bob (password `<name>-Tangerine-Quokka-47`), plain-text listeners on 127.0.0.1 high ports.
Usage: stalwart-provision.py <recovery-port> <admin:password>"""
import base64, json, sys, urllib.request

port, cred = sys.argv[1], sys.argv[2]
URL = f"http://127.0.0.1:{port}/jmap/"
AUTH = "Basic " + base64.b64encode(cred.encode()).decode()

def call(method, args):
    body = {"using": ["urn:ietf:params:jmap:core", "urn:stalwart:jmap"], "methodCalls": [[method, args, "c"]]}
    req = urllib.request.Request(URL, data=json.dumps(body).encode(), headers={"Authorization": AUTH, "Content-Type": "application/json"})
    out = json.load(urllib.request.urlopen(req))["methodResponses"][0]
    if out[0] == "error" or out[1].get("notCreated") or out[1].get("notUpdated"):
        sys.exit(f"{method}: {json.dumps(out)}")
    return out[1]

dom = call("x:Domain/set", {"create": {"d": {"name": "example.test"}}})["created"]["d"]["id"]
call("x:SystemSettings/set", {"update": {"singleton": {"defaultDomainId": dom, "defaultHostname": "mail.example.test"}}})
for user in ("alice", "bob"):
    call("x:Account/set", {"create": {user: {"@type": "User", "name": user, "domainId": dom,
        "credentials": {"0": {"@type": "Password", "secret": f"{user}-Tangerine-Quokka-47"}}}}})
listeners = {
    "http": {"name": "http", "bind": {"127.0.0.1:18481": True}, "protocol": "http", "useTls": False},
    "imap": {"name": "imap", "bind": {"127.0.0.1:18143": True}, "protocol": "imap", "useTls": False},
    "smtp": {"name": "smtp", "bind": {"127.0.0.1:18025": True}, "protocol": "smtp", "useTls": False},
    "submission": {"name": "submission", "bind": {"127.0.0.1:18587": True}, "protocol": "smtp", "useTls": False},
}
call("x:NetworkListener/set", {"create": listeners})
print("provisioned: JMAP http://127.0.0.1:18481, IMAP 127.0.0.1:18143, SMTP 18025, submission 18587")
