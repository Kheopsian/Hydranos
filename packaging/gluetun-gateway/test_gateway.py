import importlib.util
import pathlib
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('gateway', pathlib.Path(__file__).with_name('gateway.py'))
gw = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gw)
BASE = dict(hydranos='hydranos', gluetun='gluetun', network='hydra-gateway',
            engine_interface='hgvpn1', vpn_interface='tun0', subnet='172.31.254.0/29',
            hydranos_ip='172.31.254.2', gluetun_ip='172.31.254.3')


class Validation(unittest.TestCase):
    def test_invalid_configuration_refused_before_any_command(self):
        for change in ({'hydranos': '--help'}, {'engine_interface': 'lo'},
                       {'engine_interface': 'a' * 16}, {'port': 65536},
                       {'hydranos_ip': '172.31.254.3'}, {'gluetun_ip': '127.0.0.1'},
                       {'table': 254}):
            with self.subTest(change=change), patch.object(gw, 'run') as command:
                with self.assertRaises(ValueError):
                    gw.Gateway({**BASE, **change})
                command.assert_not_called()

    def test_route_priority_collision_is_never_overwritten(self):
        g = gw.Gateway(dict(BASE))
        with patch.object(g, 'ns') as command:
            command.return_value.stdout = '[{"priority":79,"table":123,"oif":"other"}]'
            with self.assertRaises(RuntimeError):
                g.route_rule(1, '-4', 79, {'oif': 'hgvpn1'}, 19975)
            self.assertEqual(command.call_count, 1)

    def test_existing_owned_route_is_idempotent(self):
        g = gw.Gateway(dict(BASE))
        with patch.object(g, 'ns') as command:
            command.return_value.stdout = '[{"priority":79,"table":19975,"oif":"hgvpn1"}]'
            g.route_rule(1, '-4', 79, {'oif': 'hgvpn1'}, 19975)
            self.assertEqual(command.call_count, 1)

    def test_absent_fib_table_with_truncated_json(self):
        g = gw.Gateway(dict(BASE))
        with patch.object(g, 'ns') as command:
            command.return_value.returncode = 2
            command.return_value.stdout = '['
            command.return_value.stderr = 'Error: ipv4: FIB table does not exist.\nDump terminated\n'
            self.assertEqual(g.routes(1, '-4', 19975), [])
            command.return_value.stderr = 'Operation not permitted'
            with self.assertRaises(RuntimeError):
                g.routes(1, '-4', 19975)

    def test_existing_firewall_rule_is_not_duplicated(self):
        g = gw.Gateway(dict(BASE))
        with patch.object(g, 'ipt') as command:
            command.return_value.returncode = 0
            g.rule('filter', 'FORWARD', '-i', 'hgvpn1', '-j', 'HYDRA_GATEWAY')
            self.assertEqual(command.call_count, 1)


if __name__ == '__main__':
    unittest.main()
