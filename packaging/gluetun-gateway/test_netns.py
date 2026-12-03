#!/usr/bin/env python3
"""Root-only integration test, isolated namespaces, no Internet or live Docker.

Models a direct ISP and a VPN serving the same address with different replies.
Exercises the real ip/iptables commands from gateway.py. Cleans its namespaces.
"""
import importlib.util
import json
import os
import pathlib
import subprocess
import time
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('gateway', pathlib.Path(__file__).with_name('gateway.py'))
gw = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gw)
real_run = gw.run
prefix = f'hgt{os.getpid()}'
names = {k: prefix + k for k in ('h', 'g', 'd', 'v', 'b')}
processes = []
pids = {}


def run(*args, check=True):
    return real_run(list(args), check=check)


def ns(k, *args, check=True):
    return run('ip', 'netns', 'exec', names[k], *args, check=check)


def pair(a, ai, aa, b, bi, ba):
    # Both endpoints created directly in isolated namespaces.
    ns(a, 'ip', 'link', 'add', ai, 'type', 'veth', 'peer', 'name', bi)
    ns(a, 'ip', 'link', 'set', bi, 'netns', names[b])
    for key, iface, addr in ((a, ai, aa), (b, bi, ba)):
        if addr:
            ns(key, 'ip', 'addr', 'add', addr, 'dev', iface)
        ns(key, 'ip', 'link', 'set', iface, 'up')


def spawn(k, code, *args):
    p = subprocess.Popen(['ip', 'netns', 'exec', names[k], 'python3', '-u', '-c', code, *args], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    processes.append(p)
    return p


SERVER = '''import socket,threading,sys,time
reply,port,iface=sys.argv[1:];port=int(port)
def serve(kind):
 s=socket.socket(socket.AF_INET,kind)
 s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
 if iface:s.setsockopt(socket.SOL_SOCKET,socket.SO_BINDTODEVICE,iface.encode()+b"\\0")
 s.bind(("203.0.113.5" if reply in ("DIRECT","VPN") else "0.0.0.0",port))
 if kind==socket.SOCK_STREAM:
  s.listen()
  while True:
   c,_=s.accept();c.recv(100);c.sendall(reply.encode());c.close()
 else:
  while True:
   _,a=s.recvfrom(100);s.sendto(reply.encode(),a)
for kind in [socket.SOCK_STREAM,socket.SOCK_DGRAM]:threading.Thread(target=serve,args=(kind,),daemon=True).start()
time.sleep(300)
'''
CLIENT = '''import socket,sys
host,port,iface,proto=sys.argv[1:]
s=socket.socket(socket.AF_INET,socket.SOCK_STREAM if proto=="tcp" else socket.SOCK_DGRAM);s.settimeout(1)
if iface:s.setsockopt(socket.SOL_SOCKET,socket.SO_BINDTODEVICE,iface.encode()+b"\\0")
try:
 s.connect((host,int(port)));s.send(b"test");print(s.recv(100).decode())
except OSError:print("BLOCKED")
'''


def probe(k, host='203.0.113.5', port=41001, iface='', proto='tcp'):
    return ns(k, 'python3', '-c', CLIENT, host, str(port), iface, proto).stdout.strip()


def start_gateway_namespace():
    pair('g', 'eth0', '192.0.2.6/30', 'd', 'gd', '192.0.2.5/30')
    pair('g', 'tun0', '198.51.100.2/30', 'v', 'vg', '198.51.100.1/30')
    pair('g', 'gwlink', '172.31.254.3/29', 'b', 'bg', None)
    ns('b', 'ip', 'link', 'set', 'bg', 'master', 'br0')
    ns('g', 'ip', 'route', 'add', 'default', 'via', '192.0.2.5')
    ns('g', 'ip', 'route', 'add', 'default', 'via', '198.51.100.1', 'dev', 'tun0', 'table', '51820')
    ns('g', 'ip', 'rule', 'add', 'pref', '101', 'lookup', '51820')
    ns('g', 'iptables', '-P', 'FORWARD', 'DROP')
    spawn('g', SERVER, 'DNS-VPN', '53', 'gwlink')
    pids['g'] = spawn('g', 'import time;time.sleep(300)').pid


c = dict(hydranos='hydra-test', gluetun='gluetun-test', network='test-gateway',
         engine_interface='hgvpn1', vpn_interface='tun0', subnet='172.31.254.0/29',
         hydranos_ip='172.31.254.2', gluetun_ip='172.31.254.3', port=41002)


def mocked_run(args, check=True):
    if args[:2] == ['docker', 'inspect']:
        k = 'h' if args[2] == c['hydranos'] else 'g'
        d = {'Id': str(pids[k]), 'State': {'Running': True, 'Pid': pids[k]},
             'NetworkSettings': {'Networks': {c['network']: {'IPAddress': c['hydranos_ip' if k == 'h' else 'gluetun_ip']}}}}
        return subprocess.CompletedProcess(args, 0, json.dumps([d]), '')
    if args[:3] == ['docker', 'network', 'inspect']:
        return subprocess.CompletedProcess(args, 0, '[{"Internal":true,"Driver":"bridge"}]', '')
    if args[:2] == ['docker', 'exec'] and args[3] == 'netstat':
        return subprocess.CompletedProcess(args, 0, '', '')
    if args[:2] == ['docker', 'exec']:
        return ns('g', *args[3:], check=check)
    return real_run(args, check=check)


try:
    if os.geteuid() != 0:
        raise SystemExit('Run with sudo: isolated network namespaces require root')
    for name in names.values():
        run('ip', 'netns', 'add', name)
    for k in names:
        ns(k, 'ip', 'link', 'set', 'lo', 'up')
    ns('b', 'ip', 'link', 'add', 'br0', 'type', 'bridge')
    ns('b', 'ip', 'link', 'set', 'br0', 'up')
    pair('h', 'eth0', '192.0.2.2/30', 'd', 'hd', '192.0.2.1/30')
    pair('h', 'hgvpn1', '172.31.254.2/29', 'b', 'bh', None)
    ns('b', 'ip', 'link', 'set', 'bh', 'master', 'br0')
    ns('h', 'ip', 'route', 'add', 'default', 'via', '192.0.2.1')
    for k in ('d', 'v'):
        ns(k, 'ip', 'addr', 'add', '203.0.113.5/32', 'dev', 'lo')
        spawn(k, SERVER, 'DIRECT' if k == 'd' else 'VPN', '41001', '')
    spawn('h', SERVER, 'INBOUND', '41002', 'hgvpn1')
    pids['h'] = spawn('h', 'import time;time.sleep(300)').pid
    start_gateway_namespace()
    time.sleep(.2)
    with patch.object(gw, 'run', mocked_run):
        gateway = gw.Gateway(c)
        gateway.reconcile()
        first = [line for line in ns('g', 'iptables-save').stdout.splitlines() if not line.startswith('#')]
        gateway.reconcile()
        assert [line for line in ns('g', 'iptables-save').stdout.splitlines() if not line.startswith('#')] == first, 'rules duplicated'
        for proto in ('tcp', 'udp'):
            assert probe('h', iface='hgvpn1', proto=proto) == 'VPN', proto
            assert probe('h', proto=proto) == 'DIRECT', proto
            assert probe('h', host='172.31.254.3', port=53, iface='hgvpn1', proto=proto) == 'DNS-VPN', 'dns'
            assert probe('v', host='198.51.100.2', port=41002, proto=proto) == 'INBOUND', 'inbound'
        assert ns('h', 'ip', '-6', 'route', 'get', '2001:db8::5', 'oif', 'hgvpn1', check=False).returncode != 0
        print('TCP/UDP VPN + direct separation + DNS + inbound + idempotence + IPv6 blocked: OK', flush=True)
        # A VPN failure makes Gluetun fall through to its ordinary eth0 route.
        ns('g', 'ip', 'route', 'del', 'default', 'table', '51820')
        for proto in ('tcp', 'udp'):
            assert probe('h', iface='hgvpn1', proto=proto) == 'BLOCKED', 'VPN leak after route loss'
            assert probe('h', proto=proto) == 'DIRECT'
        ns('g', 'ip', 'route', 'add', 'default', 'via', '198.51.100.1', 'dev', 'tun0', 'table', '51820')
        assert probe('h', iface='hgvpn1') == 'VPN'
        print('VPN route loss blocks VPN1 only, recovery: OK', flush=True)
        # Simulate a Companion recreation while keeping Hydranos and its
        # interface alive, as an internal Docker bridge does.
        for pid in ns('g', 'ip', 'netns', 'pids', names['g']).stdout.split():
            run('kill', pid, check=False)
        time.sleep(.2)
        run('ip', 'netns', 'del', names['g'])
        assert probe('h', iface='hgvpn1') == 'BLOCKED'
        assert probe('h') == 'DIRECT'
        run('ip', 'netns', 'add', names['g'])
        ns('g', 'ip', 'link', 'set', 'lo', 'up')
        start_gateway_namespace()
        gateway.reconcile()
        # ARP may still cache the old MAC. Docker changes it too; neighbour
        # expiry must recover without restarting the unaffected engine.
        time.sleep(.2)
        assert probe('h', iface='hgvpn1') == 'VPN'
        assert probe('h') == 'DIRECT'
        print('Gateway namespace recreation without restarting Hydranos: OK', flush=True)
finally:
    for p in processes:
        p.terminate()
    for p in processes:
        try:p.wait(timeout=2)
        except subprocess.TimeoutExpired:p.kill()
    for name in reversed(list(names.values())):
        run('ip', 'netns', 'del', name, check=False)
