import contextlib
import io
import json
import socket
import threading
import unittest
from argparse import Namespace

from cycling_devtools.connectivity.ble_http import (
    PHONE_FRAME,
    Channel,
    frame,
    parse_requests,
    request_bytes,
    run_requests,
    take_frame,
)
from cycling_devtools.connectivity.bluez import choose


class FakeDevice:
    """The device side of the sync channel over a SEQPACKET socket, as the firmware frames it."""

    def __init__(self, sock, answer=True):
        self.sock, self.answer = sock, answer
        self.stream = b''
        self.requests = []
        self.frame_sizes = []
        self.thread = threading.Thread(target=self.serve, daemon=True)
        self.thread.start()

    def frame(self):
        while (taken := take_frame(self.stream)) is None:
            part = self.sock.recv(4096)
            if not part:
                raise EOFError
            self.stream += part
        payload, self.stream = taken
        return payload

    def serve(self):
        try:
            while True:
                request = b''
                while not complete(request):
                    part = self.frame()
                    self.frame_sizes.append(2 + len(part))
                    request += part
                self.requests.append(request)
                if not self.answer:
                    self.sock.close()
                    return
                body = b'{"path":"%s"}' % request.split(b' ')[1] + b'.' * 300
                response = b'HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n' % len(body) + body
                for at in range(0, len(response), 100):
                    self.sock.send(frame(response[at : at + 100]))
                self.sock.send(frame(b''))
        except EOFError, OSError:
            pass


def complete(request):
    head, separator, body = request.partition(b'\r\n\r\n')
    if not separator:
        return False
    length = next(
        (int(line.split(b':')[1]) for line in head.split(b'\r\n') if line.lower().startswith(b'content-length:')), 0
    )
    return len(body) >= length


class ChannelTest(unittest.TestCase):
    def connect(self, **device):
        phone, other = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
        phone.settimeout(5)
        self.addCleanup(other.close)
        self.addCleanup(phone.close)
        return Channel(phone), FakeDevice(other, **device)

    def test_requests_and_responses_cross_the_framed_channel(self):
        channel, device = self.connect()
        put = request_bytes('PUT', '/api/wifi', b'{"ssid":"nope-xyz","password":"12345678"}')
        for request in (request_bytes('GET', '/api/status'), put):
            response, sdus, _ = channel.exchange(request, 48)
            self.assertGreater(sdus, 1)
            self.assertTrue(response.startswith(b'HTTP/1.1 200 OK'))
            self.assertIn(b'.' * 300, response)
        self.assertEqual(device.requests, [request_bytes('GET', '/api/status'), put])

    def test_a_long_request_spans_frames_of_at_most_phone_frame_bytes(self):
        channel, device = self.connect()
        request = request_bytes('PUT', '/api/workouts', b'x' * 2500)
        channel.exchange(request, 48)
        self.assertEqual(sum(size - 2 for size in device.frame_sizes), len(request))
        self.assertEqual(max(device.frame_sizes), PHONE_FRAME)

    def test_a_closed_channel_is_a_json_error_and_a_failure(self):
        channel, _ = self.connect(answer=False)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = run_requests(channel, [('GET', '/api/status', b'')], Namespace(piece=48, body=False))
        report = json.loads(out.getvalue())
        self.assertEqual(code, 1)
        self.assertEqual(report['error'], 'device closed the channel')
        self.assertEqual(report['frames'], {'sent': 1, 'received': 0})


class RequestTest(unittest.TestCase):
    def test_a_request_declares_its_body(self):
        self.assertEqual(
            request_bytes('PUT', '/api/time', b'12'),
            b'PUT /api/time HTTP/1.1\r\nHost: vana\r\nContent-Length: 2\r\nContent-Type: application/json\r\n\r\n12',
        )

    def test_a_body_follows_its_method_and_path(self):
        self.assertEqual(
            parse_requests(['post', '/api/wifi/scan', 'GET', '/api/wifi', 'PUT', '/api/wifi', '{"ssid":"x"}']),
            [('POST', '/api/wifi/scan', b''), ('GET', '/api/wifi', b''), ('PUT', '/api/wifi', b'{"ssid":"x"}')],
        )
        with self.assertRaises(ValueError):
            parse_requests(['GET'])
        with self.assertRaises(ValueError):
            parse_requests(['/api/status'])


class DiscoveryTest(unittest.TestCase):
    def test_the_first_device_advertising_or_linked_wins(self):
        devices = [{'Address': 'A'}, {'Address': 'B', 'Connected': True}, {'Address': 'C', 'RSSI': -60}]
        self.assertEqual(choose(devices)['Address'], 'B')
        self.assertIsNone(choose(devices[:1]))


if __name__ == '__main__':
    unittest.main()
