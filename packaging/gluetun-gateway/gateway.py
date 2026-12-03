#!/usr/bin/env python3
"""Reconcile a dedicated engine interface through an existing Gluetun namespace.

Runs on the Docker host as root. No VPN credentials, default route changes,
firewall flushes or container lifecycle operations. See README.md.
"""
import argparse
import ipaddress
import json
import re
import subprocess
import time


def run(args, check=True):
    p = subprocess.run(args, text=True, capture_output=True, timeout=15)
    if check and p.returncode:
        raise RuntimeError(f'{args[0]} failed: {p.stderr.strip()}')
    return p


def validate(c):
    for key in ('hydranos', 'gluetun', 'network', 'engine_interface', 'vpn_interface'):
        if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]{0,62}', c[key]):
            raise ValueError(f'invalid {key}')
    for key in ('engine_interface', 'vpn_interface'):
        if len(c[key]) > 15 or c[key] == 'lo':
            raise ValueError(f'invalid {key}')
    if not c['vpn_interface'].startswith(('tun', 'wg')):
        raise ValueError('vpn_interface must name a tun or WireGuard interface')
    subnet = ipaddress.IPv4Network(c['subnet'])
    h, g = (ipaddress.IPv4Address(c[k]) for k in ('hydranos_ip', 'gluetun_ip'))
    if h == g or any(x not in subnet or x in (subnet.network_address, subnet.broadcast_address) for x in (h, g)):
        raise ValueError('distinct usable addresses in the dedicated subnet required')
    c.setdefault('port', 0)
    if not isinstance(c['port'], int) or not 0 <= c['port'] <= 65535:
        raise ValueError('port must be 0 (outbound only) or 1..65535')
    c.setdefault('table', 19975)
    if not isinstance(c['table'], int) or not 10000 <= c['table'] <= 30000:
        raise ValueError('use a dedicated table number in 10000..30000')
    return c


def inspect(name):
    d = json.loads(run(['docker', 'inspect', name]).stdout)[0]
    if not d['State']['Running'] or d['State']['Pid'] <= 0:
        raise RuntimeError(f'{name} is not running')
    return d


class Gateway:
    def __init__(self, c):
        self.c = validate(c)

    def ns(self, pid, *args, check=True):
        return run(['nsenter', '-t', str(pid), '-n', *args], check=check)

    def ipt(self, *args, check=True):
        # Gluetun may use iptables-legacy while the host uses nft. Always use
        # its own binary: a second backend would not override its DROP policy.
        return run(['docker', 'exec', self.c['gluetun'], 'iptables', '-w', '5', *args], check=check)

    def rule(self, table, chain, *rule):
        if self.ipt('-t', table, '-C', chain, *rule, check=False).returncode:
            self.ipt('-t', table, '-I', chain, '1', *rule)

    def route_rule(self, pid, family, pref, selector, table):
        rules = json.loads(self.ns(pid, 'ip', family, '-j', 'rule').stdout)
        for rule in rules:
            for field in ('src', 'dst'):
                if field + 'len' in rule:
                    rule[field] = f"{rule[field]}/{rule[field + 'len']}"
        wanted = {'priority': pref, 'table': table, **selector}
        matches = [r for r in rules if r.get('priority') == pref]
        if matches:
            if len(matches) != 1 or any(str(matches[0].get(k)) != str(v) for k, v in wanted.items()):
                raise RuntimeError(f'routing priority {pref} is already owned by another rule: {matches}')
            return
        args = ['ip', family, 'rule', 'add', 'pref', str(pref)]
        for k, v in selector.items():
            args += [{'oif': 'oif', 'src': 'from', 'dst': 'to'}[k], str(v)]
        self.ns(pid, *args, 'lookup', str(table))

    def routes(self, pid, family, table):
        result = self.ns(pid, 'ip', family, '-j', 'route', 'show', 'table', str(table), check=False)
        if result.returncode:
            # Some iproute2 releases print just "[" for an absent FIB table.
            if 'FIB table does not exist' in result.stderr:
                return []
            raise RuntimeError(f'cannot inspect routing table: {result.stderr.strip()}')
        return json.loads(result.stdout)

    def reconcile(self):
        c = self.c
        h, g = inspect(c['hydranos']), inspect(c['gluetun'])
        hp, gp = h['State']['Pid'], g['State']['Pid']
        net = json.loads(run(['docker', 'network', 'inspect', c['network']]).stdout)[0]
        if not net.get('Internal') or net.get('Driver') != 'bridge':
            raise RuntimeError('the gateway network must be an internal Docker bridge')
        for d, key in ((h, 'hydranos_ip'), (g, 'gluetun_ip')):
            n = d['NetworkSettings']['Networks'].get(c['network'], {})
            if n.get('IPAddress') != c[key]:
                raise RuntimeError(f'{key} is not attached at the configured address')
        def interface(pid, addr):
            links = json.loads(self.ns(pid, 'ip', '-j', 'addr').stdout)
            return next((x['ifname'] for x in links if any(a.get('local') == addr for a in x.get('addr_info', []))), None)
        hi, gi = interface(hp, c['hydranos_ip']), interface(gp, c['gluetun_ip'])
        if hi != c['engine_interface'] or not gi:
            raise RuntimeError('dedicated interface missing or has the wrong name')
        if hi == interface(hp, h['NetworkSettings']['Networks'].get('bridge', {}).get('IPAddress', '')):
            raise RuntimeError('dedicated interface required')
        vpn = c['vpn_interface']
        if c['port']:
            sockets = run(['docker', 'exec', c['gluetun'], 'netstat', '-lnut']).stdout
            for line in sockets.splitlines():
                cols = line.split()
                if len(cols) >= 4 and cols[0].startswith(('tcp', 'udp')) and cols[3].rsplit(':', 1)[-1] == str(c['port']):
                    raise RuntimeError('forwarded port is already used by a client inside Gluetun')
        # No packet from this bridge may be forwarded anywhere but the VPN.
        # Scope the jumps to this link; Gluetun's existing chains stay intact.
        chain = 'HYDRA_GATEWAY'
        self.ipt('-N', chain, check=False)
        self.rule('filter', chain, '-j', 'DROP')
        self.rule('filter', chain, '-i', gi, '-s', c['hydranos_ip'], '-o', vpn, '-j', 'ACCEPT')
        self.rule('filter', chain, '-i', vpn, '-o', gi, '-d', c['hydranos_ip'], '-m', 'conntrack', '--ctstate', 'ESTABLISHED,RELATED', '-j', 'ACCEPT')
        for proto in ('tcp', 'udp'):
            self.rule('filter', 'INPUT', '-i', gi, '-s', c['hydranos_ip'], '-d', c['gluetun_ip'], '-p', proto, '--dport', '53', '-j', 'ACCEPT')
            if c['port']:
                self.rule('filter', chain, '-i', vpn, '-o', gi, '-d', c['hydranos_ip'], '-p', proto, '--dport', str(c['port']), '-j', 'ACCEPT')
                self.rule('nat', 'PREROUTING', '-i', vpn, '-p', proto, '--dport', str(c['port']), '-m', 'comment', '--comment', 'hydranos-gateway', '-j', 'DNAT', '--to-destination', f"{c['hydranos_ip']}:{c['port']}")
        self.rule('filter', 'FORWARD', '-i', gi, '-j', chain)
        self.rule('filter', 'FORWARD', '-o', gi, '-j', chain)
        self.rule('nat', 'POSTROUTING', '-s', c['hydranos_ip'], '-o', vpn, '-m', 'comment', '--comment', 'hydranos-gateway', '-j', 'MASQUERADE')
        # Return traffic must reach the dedicated bridge before Gluetun's
        # catch-all WireGuard policy. The ordinary main/default routes stay.
        self.route_rule(gp, '-4', 79, {'dst': c['subnet']}, 'main')
        self.ns(gp, 'sysctl', '-q', '-w', 'net.ipv4.ip_forward=1')
        table = c['table']
        for family in ('-4', '-6'):
            routes = self.routes(hp, family, table)
            for route in routes:
                if (route.get('dst') not in ('default', c['subnet'])
                        or (route.get('type') != 'unreachable' and route.get('dev', hi) != hi)
                        or route.get('gateway', c['gluetun_ip']) != c['gluetun_ip']
                        or route.get('type', 'unicast') not in ('unicast', 'unreachable')):
                    raise RuntimeError(f'routing table is already owned by another configuration: {route}')
        # SO_BINDTODEVICE selects this table. Unreachable defaults terminate
        # lookup rather than falling through to the direct connection.
        self.ns(hp, 'ip', '-4', 'route', 'replace', 'unreachable', 'default', 'metric', '32760', 'table', str(table))
        self.ns(hp, 'ip', '-6', 'route', 'replace', 'unreachable', 'default', 'table', str(table))
        self.ns(hp, 'ip', '-4', 'route', 'replace', c['subnet'], 'dev', hi, 'scope', 'link', 'table', str(table))
        self.ns(hp, 'ip', '-4', 'route', 'replace', 'default', 'via', c['gluetun_ip'], 'dev', hi, 'metric', '10', 'table', str(table))
        self.route_rule(hp, '-4', 79, {'oif': hi}, table)
        self.route_rule(hp, '-4', 80, {'src': c['hydranos_ip']}, table)
        self.route_rule(hp, '-6', 79, {'oif': hi}, table)
        state = (h['Id'], g['Id'])
        if getattr(self, '_previous', None) != state:
            self.ns(hp, 'ip', 'neigh', 'del', c['gluetun_ip'], 'dev', hi, check=False)
        self._previous = state
        return state


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--config', required=True)
    p.add_argument('--once', action='store_true')
    a = p.parse_args()
    gateway = Gateway(json.load(open(a.config)))
    previous = None
    while True:
        try:
            state = gateway.reconcile()
            if state != previous:
                print('Gateway ready; container namespaces reconciled', flush=True)
                previous = state
        except (RuntimeError, ValueError, OSError, subprocess.TimeoutExpired) as e:
            if a.once:
                raise
            print(f'Gateway unavailable: {e}', flush=True)
        if a.once:
            return
        time.sleep(5)


if __name__ == '__main__':
    main()
