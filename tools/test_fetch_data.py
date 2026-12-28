"""Tests of tools/fetch_data.py that download nothing from the network: what a whole run does after the files, and how a file is
fetched from a server of this computer, which needs curl (python3 -m unittest test_fetch_data)."""
import contextlib
import hashlib
import http.server
import os
import shutil
import socket
import sys
import tempfile
import threading
import types
import unittest
import warnings

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fetch_data  # noqa: E402


class WholeRun(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.calls = []
        self.saved = {name: getattr(fetch_data, name) for name in ("fetch", "fetch_small", "convert", "fetch_sky", "log")}
        self.saved_run = fetch_data.subprocess.run
        self.saved_exe = (fetch_data.jxlset.marsrover, fetch_data.jxlset.tools_available)
        self.saved_data = fetch_data.DATA
        self.saved_argv = sys.argv
        fetch_data.fetch = lambda url, rel, conns: None
        fetch_data.fetch_small = lambda url, rel: None
        fetch_data.convert = lambda rel: True
        fetch_data.fetch_sky = lambda: True
        fetch_data.log = lambda text: None
        fetch_data.jxlset.marsrover = lambda: "/x/marsrover"
        fetch_data.jxlset.tools_available = lambda: True
        self.code = {}

        def run(cmd, env=None):
            self.calls.append(cmd)
            name = "make_bodies" if cmd[1].endswith("make_bodies.py") else cmd[1]
            return types.SimpleNamespace(returncode=self.code.get(name, 0))

        fetch_data.subprocess.run = run

    def tearDown(self):
        for name, f in self.saved.items():
            setattr(fetch_data, name, f)
        fetch_data.subprocess.run = self.saved_run
        fetch_data.jxlset.marsrover, fetch_data.jxlset.tools_available = self.saved_exe
        fetch_data.DATA = self.saved_data
        sys.argv = self.saved_argv
        self.dir.cleanup()

    def main(self, *args):
        sys.argv = ["fetch_data.py", "--data", self.dir.name, *args]
        self.calls.clear()
        return fetch_data.main()

    def steps(self):
        return ["make_bodies" if c[1].endswith("make_bodies.py") else " ".join(c[1:2] + c[-1:]) for c in self.calls]

    def test_audit_checks_the_bytes_offline(self):
        os.mkdir(os.path.join(self.dir.name, "spice"))
        path = os.path.join(self.dir.name, "spice", "de440s.bsp")
        with open(path, "wb") as f:
            f.write(b"abc")
        with open(os.path.join(self.dir.name, "MANIFEST.tsv"), "w") as f:
            f.write("date\tspice/de440s.bsp\t3\t%s\turl\n" % fetch_data.sha256(path))
        self.assertEqual(self.main("--audit", "de440s"), 0)
        with open(path, "wb") as f:
            f.write(b"abd")
        self.assertEqual(self.main("--audit", "de440s"), 1)
        self.assertEqual(self.calls, [])

    def test_a_whole_run_repairs_the_maps_of_the_bodies_fetches_the_places_and_checks_everything(self):
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps(), ["prepare-overview " + self.dir.name, "make_bodies", "ctx-fetch all-places", "check-data " + self.dir.name])
        self.assertEqual(self.calls[1][-3:], ["--data", self.dir.name, "--repair"])
        self.assertEqual(self.calls[-1][1:3], ["check-data", "--all"])
        # a bodies.json (of an older or an interrupted conversion) does not stand for the maps: the converter says what is missing
        os.makedirs(os.path.join(self.dir.name, "bodies", "maps"))
        open(os.path.join(self.dir.name, "bodies", "maps", "bodies.json"), "w").close()
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps(), ["prepare-overview " + self.dir.name, "make_bodies", "ctx-fetch all-places", "check-data " + self.dir.name])

    def test_data_that_the_check_finds_incomplete_fails_the_run(self):
        self.code["check-data"] = 1
        self.assertEqual(self.main(), 1)
        self.assertEqual(self.steps()[-1], "check-data " + self.dir.name)
        # without a build of the game there is nothing to check with, and the places come when played
        fetch_data.jxlset.marsrover = lambda: None
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps(), ["make_bodies"])

    def test_a_failed_step_fails_the_run_and_a_partial_run_does_neither(self):
        self.code["ctx-fetch"] = 1
        self.assertEqual(self.main(), 1)
        self.code = {"make_bodies": 1}
        self.assertEqual(self.main(), 1)
        self.assertIn("ctx-fetch all-places", self.steps(), "the places are fetched even when the maps fail")
        self.code = {}
        self.assertEqual(self.main("dem"), 0)
        self.assertEqual(self.calls, [])
        self.assertEqual(self.main("--no-convert"), 0)
        self.assertEqual(self.calls, [])

    def test_a_quarter_size_copy_that_names_no_set_is_made_again_and_a_named_one_is_left_alone(self):
        quarter = os.path.join(self.dir.name, "sky", "milkyway_2020_64k_gal_quarter.jxlset")
        os.makedirs(quarter)
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps()[0], "convert-data sky/milkyway_2020_64k_gal_quarter.jxlset")
        self.assertEqual(self.calls[0][2:4], ["--data", self.dir.name])
        self.code["convert-data"] = 1
        self.assertEqual(self.main(), 1)
        self.assertIn("ctx-fetch all-places", self.steps(), "the rest of the run goes on")
        self.code = {}
        with open(os.path.join(quarter, "quarter_of.json"), "w") as f:
            f.write('{"bytes":3206374253,"mtime_ns":1798020243429424000,"of":"milkyway_2020_64k_gal.exr"}')
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps(), ["prepare-overview " + self.dir.name, "make_bodies", "ctx-fetch all-places", "check-data " + self.dir.name])

    def test_a_quarter_size_copy_whose_file_names_only_its_picture_is_made_again(self):
        quarter = os.path.join(self.dir.name, "sky", "milkyway_2020_64k_gal_quarter.jxlset")
        os.makedirs(quarter)
        mark = os.path.join(quarter, "quarter_of.json")
        idle = ["prepare-overview " + self.dir.name, "make_bodies", "ctx-fetch all-places", "check-data " + self.dir.name]
        # the file of an earlier version, and files that name no revision either (the game reads the size as an unsigned 64 bit number)
        for text in ('{"of":"milkyway_2020_64k_gal.exr"}', "", "not json", "[200557]", '{"of":"milkyway_2020_64k_gal.exr","bytes":"200557"}',
                     '{"bytes":200557.0}', '{"bytes":true}', '{"bytes":-1}', '{"bytes":18446744073709551616}', '{"mtime_ns":1798100281341196811}'):
            with open(mark, "w") as f:
                f.write(text)
            self.assertEqual(self.main(), 0)
            self.assertEqual(self.steps(), ["convert-data sky/milkyway_2020_64k_gal_quarter.jxlset"] + idle, text)
        # made again, it names the revision of its set: the next run has nothing to do
        with open(mark, "w") as f:
            f.write('{"bytes":200557,"mtime_ns":1798100281341196811,"of":"milkyway_2020_64k_gal.exr"}')
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps(), idle)
        repair = ["convert-data sky/milkyway_2020_64k_gal_quarter.jxlset"] + idle
        parent = os.path.join(self.dir.name, "sky", "milkyway_2020_64k_gal.jxlset")
        os.makedirs(parent)
        with open(os.path.join(parent, "index.json"), "w") as f:
            f.write('{"source":{"bytes":200556,"mtime_ns":1798100281341196811,"name":"milkyway_2020_64k_gal.exr"}}')
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps(), repair)
        for text in ('{"bytes":0}', '{"bytes":18446744073709551615,"of":"milkyway_2020_64k_gal.exr"}'):
            with open(mark, "w") as f:
                f.write(text)
            self.assertEqual(self.main(), 0)
            self.assertEqual(self.steps(), repair, text)

    def test_without_the_game_or_the_libjxl_tools_the_places_come_when_played(self):
        fetch_data.jxlset.tools_available = lambda: False
        self.assertEqual(self.main(), 0)
        self.assertNotIn("ctx-fetch all-places", self.steps())


PAYLOAD = b"KPL/LSK\n" + b"validly transferred fixture bytes\n" * 8
REL = "spice/naif0012.tls"


def unsized(h, close=False):
    """The answer to HEAD of a server that does not say how long the file is: one that sends it in chunks, or (`close`) one
    that just ends the connection after it."""
    h.send_response(200)
    if close:
        h.send_header("Connection", "close")
    else:
        h.send_header("Transfer-Encoding", "chunked")
    h.end_headers()
    h.close_connection = close


def cut(h):
    h.wfile.flush()
    h.connection.shutdown(socket.SHUT_RDWR)
    h.close_connection = True


def chunked(h, data, stop=None):
    """`data` in two chunks and the chunk that ends them; `stop`: "middle" cuts the connection inside the second chunk, "end"
    after all the data, before the chunk that ends them, and "length" half way through a body that is not in chunks but has its
    Content-Length."""
    h.send_response(200)
    half = len(data) // 2
    if stop == "length":
        h.send_header("Content-Length", str(len(data)))
        h.end_headers()
        h.wfile.write(data[:half])
        return cut(h)
    h.send_header("Transfer-Encoding", "chunked")
    h.end_headers()
    h.wfile.write(b"%x\r\n" % half + data[:half] + b"\r\n")
    if stop == "middle":
        h.wfile.write(b"%x\r\n" % (len(data) - half) + data[half:half + 10])
        return cut(h)
    h.wfile.write(b"%x\r\n" % (len(data) - half) + data[half:] + b"\r\n")
    if stop == "end":
        return cut(h)
    h.wfile.write(b"0\r\n\r\n")


def closing(h, data):
    """`data` with nothing that says where it ends but the end of the connection."""
    h.send_response(200)
    h.send_header("Connection", "close")
    h.end_headers()
    h.wfile.write(data)
    h.close_connection = True


def sized(h, data=b"", status=200):
    h.send_response(status)
    h.send_header("Content-Length", str(len(data)))
    h.end_headers()
    if h.command != "HEAD":
        h.wfile.write(data)


def ranged(h, data):
    """`data`, or the range of it that is asked for."""
    asked = h.headers.get("Range")
    if asked is None:
        return sized(h, data)
    first, last = asked[len("bytes="):].split("-")
    piece = data[int(first):int(last) + 1 if last else len(data)]
    h.send_response(206)
    h.send_header("Content-Range", "bytes %d-%d/%d" % (int(first), int(first) + len(piece) - 1, len(data)))
    h.send_header("Content-Length", str(len(piece)))
    h.end_headers()
    h.wfile.write(piece)


class Answers(http.server.BaseHTTPRequestHandler):
    """What the server of a test answers is the test's `head` and `get`."""
    protocol_version = "HTTP/1.1"

    def do_HEAD(self):
        self.server.seen.append(("HEAD", self.headers.get("Range")))
        self.server.head(self)

    def do_GET(self):
        self.server.seen.append(("GET", self.headers.get("Range")))
        self.server.get(self)

    def log_message(self, *args):
        pass


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True

    def handle_error(self, request, client_address):
        pass  # curl was stopped, or the test cut the connection


class Download(unittest.TestCase):
    """fetch() with the real curl against a server of this computer (HTTP/1.1)."""

    def setUp(self):
        if shutil.which("curl") is None:
            self.skipTest("prerequisite missing: curl")
        self.server = Server(("127.0.0.1", 0), Answers)
        self.server.seen = []
        self.server.head = unsized
        self.server.get = lambda h: chunked(h, PAYLOAD)
        threading.Thread(target=self.server.serve_forever, args=(0.01,), daemon=True).start()
        self.url = "http://127.0.0.1:%d/naif0012.tls" % self.server.server_address[1]
        self.dir = tempfile.TemporaryDirectory()
        self.saved = {name: getattr(fetch_data, name) for name in ("DATA", "FILES", "SMALL", "log")}
        self.saved_sleep, self.saved_run, self.saved_sync = fetch_data.time.sleep, fetch_data.subprocess.run, fetch_data.os.fsync
        self.saved_argv = sys.argv
        self.said, self.slept, self.synced = [], [], []
        fetch_data.DATA = self.dir.name
        fetch_data.log = self.said.append
        fetch_data.time.sleep = lambda seconds: (self.slept.append(seconds), self.saved_sleep(0.005))
        fetch_data.os.fsync = lambda fd: (self.synced.append(os.fstat(fd).st_size), self.saved_sync(fd))

    def tearDown(self):
        for name, value in self.saved.items():
            setattr(fetch_data, name, value)
        fetch_data.time.sleep, fetch_data.subprocess.run, fetch_data.os.fsync = self.saved_sleep, self.saved_run, self.saved_sync
        sys.argv = self.saved_argv
        self.server.shutdown()
        self.server.server_close()
        self.dir.cleanup()

    def fetch(self):
        del self.server.seen[:], self.said[:], self.slept[:], self.synced[:]
        with warnings.catch_warnings():
            warnings.simplefilter("ignore", ResourceWarning)  # a range leaves the pipe of its curl to be closed with it
            fetch_data.fetch(self.url, REL, 12)

    @contextlib.contextmanager
    def failing(self):
        """Without what curl writes to the standard error about a transfer that fails."""
        kept, null = os.dup(2), os.open(os.devnull, os.O_WRONLY)
        os.dup2(null, 2)
        os.close(null)
        try:
            yield
        finally:
            os.dup2(kept, 2)
            os.close(kept)

    def files(self):
        """Every file of the data folder."""
        return sorted(os.path.relpath(os.path.join(d, f), self.dir.name) for d, _, names in os.walk(self.dir.name) for f in names)

    def assert_published(self):
        """The file is there, whole and alone, and MANIFEST.tsv records it once."""
        self.assertEqual(self.files(), ["MANIFEST.tsv", REL])
        with open(os.path.join(self.dir.name, REL), "rb") as f:
            self.assertEqual(f.read(), PAYLOAD)
        with open(os.path.join(self.dir.name, "MANIFEST.tsv")) as f:
            lines = f.read().splitlines()
        self.assertEqual([line.split("\t")[1:] for line in lines], [[REL, str(len(PAYLOAD)), hashlib.sha256(PAYLOAD).hexdigest(), self.url]])

    def assert_nothing(self, why):
        """The download failed with `why`, and left no file at all."""
        with self.assertRaises(RuntimeError) as failure, self.failing():
            self.fetch()
        self.assertIn(why, str(failure.exception))
        self.assertEqual(self.files(), [])

    def unpublish(self):
        os.remove(os.path.join(self.dir.name, REL))
        os.remove(os.path.join(self.dir.name, "MANIFEST.tsv"))

    def streams(self):
        """The requests for the whole file that the server saw."""
        return self.server.seen.count(("GET", None))

    def test_a_file_whose_size_the_server_does_not_give_comes_whole_over_one_connection(self):
        # as the server of the review: no Content-Length for HEAD or GET, the body in chunks, no ranges
        self.fetch()
        self.assert_published()
        self.assertEqual(self.server.seen, [("HEAD", None), ("GET", "bytes=0-0"), ("GET", None)])
        self.assertEqual(len(self.said), 2, self.said)
        self.assertEqual(self.said[0], "  naif0012.tls comes over one connection: the server does not say how long it is")
        self.assertRegex(self.said[1], r"^done spice/naif0012\.tls 280 B in \d+s \(\d+\.\d MB/s\) sha256=[0-9a-f]{16}$")
        self.assertEqual((self.slept, self.synced), ([], [280]), "the whole file is on the disk before it gets its name")
        # what is there is not fetched again: there is no size to compare it with
        self.fetch()
        self.assert_published()
        self.assertEqual((self.streams(), self.said), (0, ["skip spice/naif0012.tls (280 B already present)"]))
        # a server that gives the size only with the file itself
        self.unpublish()
        self.server.get = lambda h: sized(h, PAYLOAD)
        self.fetch()
        self.assert_published()
        self.assertEqual(self.streams(), 1)

    def test_a_transfer_that_is_cut_short_is_begun_again_and_never_published(self):
        left = [2]

        def get(h):
            if h.headers.get("Range") is None and left[0] > 0:
                left[0] -= 1
                return chunked(h, PAYLOAD, "middle")
            chunked(h, PAYLOAD)

        self.server.get = get
        with self.failing():
            self.fetch()
        self.assert_published()
        self.assertEqual((self.streams(), self.slept), (3, [10, 10]))
        # one that is always cut short is given up after five transfers, with nothing left of it
        self.unpublish()
        for stop in ("middle", "end", "length"):
            self.server.get = lambda h, stop=stop: chunked(h, PAYLOAD, stop)
            self.assert_nothing("keeps failing")
            self.assertEqual((self.streams(), self.slept), (5, [10, 10, 10, 10]), stop)

    def test_an_answer_that_ends_with_the_connection_is_refused_whole_or_cut_short(self):
        self.server.head = lambda h: unsized(h, close=True)
        for data in (PAYLOAD, PAYLOAD[:100]):
            self.server.get = lambda h, data=data: closing(h, data)
            self.assert_nothing("nor marks where it ends")
            self.assertEqual((self.streams(), self.slept), (1, []))

    def test_an_error_or_an_empty_answer_is_not_a_file(self):
        # the whole file is refused, though a request for its first byte was answered with it
        self.server.get = lambda h: chunked(h, PAYLOAD) if h.headers.get("Range") else sized(h, b"<html>503 busy</html>", 503)
        self.assert_nothing("keeps failing")
        self.assertEqual((self.streams(), self.slept), (5, [10, 10, 10, 10]))
        self.server.get = lambda h: h.wfile.write(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n")
        self.assert_nothing("the server reports an empty file for " + self.url)
        self.assertEqual(self.streams(), 1)
        # nor is a page that the server sends whole and as if all were well
        self.server.get = lambda h: h.wfile.write(b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\r\n"
                                                  b"12\r\n<html>moved</html>\r\n0\r\n\r\n")
        self.assert_nothing("a page of HTML")
        self.assertEqual((self.streams(), self.slept), (1, []))
        # a request for the first byte that fails is not taken for a server without ranges: the next pass asks again
        for status in (503, 404, 416):
            self.server.get = lambda h, status=status: sized(h, b"<html>refused</html>", status)
            self.assert_nothing("no answer to the request for the first byte of " + self.url)
            self.assertEqual(self.server.seen, [("HEAD", None), ("GET", "bytes=0-0")])
        # a server that does not answer HEAD with the file is asked nothing more, as before
        self.server.head = lambda h: sized(h, status=503)
        self.assert_nothing("no Content-Length for " + self.url)
        self.assertEqual(self.server.seen, [("HEAD", None)])

    def test_what_an_earlier_download_in_ranges_left_is_not_taken_for_the_file(self):
        dest = os.path.join(self.dir.name, REL)
        os.makedirs(os.path.dirname(dest))

        def leave():
            """A part file that its state calls whole, as a download in ranges leaves them."""
            for name, text in ((dest + ".part", "x" * 1000), (dest + ".state", '{"size": 1000, "seg": 1000, "done": [1000]}')):
                with open(name, "w") as f:
                    f.write(text)

        leave()
        self.fetch()
        self.assert_published()
        # nor is it published, or left, when the transfer fails
        self.unpublish()
        leave()
        self.server.get = lambda h: chunked(h, PAYLOAD) if h.headers.get("Range") else sized(h, status=404)
        self.assert_nothing("keeps failing")
        # nor when curl ends well without writing the file (an earlier curl, of an empty answer)
        leave()

        def curl(cmd):
            with open(cmd[cmd.index("-D") + 1], "w") as f:
                f.write("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            return types.SimpleNamespace(returncode=0)

        fetch_data.subprocess.run = curl
        with self.assertRaises(RuntimeError) as failure:
            fetch_data.Stream(self.url, dest).run()
        self.assertEqual((str(failure.exception), self.files()), ("the server reports an empty file for " + self.url, []))

    def test_a_server_that_tells_the_size_with_the_first_byte_is_fetched_in_ranges(self):
        self.server.get = lambda h: ranged(h, PAYLOAD)
        self.fetch()
        self.assert_published()
        self.assertEqual(self.server.seen, [("HEAD", None), ("GET", "bytes=0-0"), ("GET", "bytes=0-279")])
        self.assertEqual(len(self.said), 1, self.said)
        self.assertRegex(self.said[0], r"^done spice/naif0012\.tls 280 B in ")
        self.fetch()
        self.assertEqual((self.server.seen, self.said), ([("HEAD", None), ("GET", "bytes=0-0")], ["skip spice/naif0012.tls (280 B already present)"]))
        # an answer that is not that one byte with the size of the whole does not give the size
        hdr = os.path.join(self.dir.name, "hdr")
        for answer in (lambda h: sized(h, PAYLOAD), lambda h: sized(h, PAYLOAD[:1]), lambda h: sized(h),
                       lambda h: h.wfile.write(b"HTTP/1.1 200 OK\r\nContent-Range: bytes 0-0/280\r\nContent-Length: 1\r\n\r\nK"),
                       lambda h: h.wfile.write(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/*\r\nContent-Length: 1\r\n\r\nK"),
                       lambda h: h.wfile.write(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-1/280\r\nContent-Length: 2\r\n\r\nKP"),
                       lambda h: h.wfile.write(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 5-5/280\r\nContent-Length: 1\r\n\r\nS"),
                       lambda h: h.wfile.write(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/280\r\nContent-Length: 0\r\n\r\n")):
            self.server.get = answer
            self.assertIsNone(fetch_data.ranged_size(self.url, hdr))
            self.assertFalse(os.path.exists(hdr))
        self.server.get = lambda h: sized(h, status=503)
        self.assertRaises(RuntimeError, fetch_data.ranged_size, self.url, hdr)
        self.assertFalse(os.path.exists(hdr))
        self.server.get = lambda h: ranged(h, PAYLOAD)
        self.assertEqual(fetch_data.ranged_size(self.url, hdr), 280)

    def test_a_server_that_gives_the_size_is_fetched_as_before(self):
        self.server.head = lambda h: sized(h, PAYLOAD)
        self.server.get = lambda h: ranged(h, PAYLOAD)
        self.fetch()
        self.assert_published()
        self.assertEqual(self.server.seen, [("HEAD", None), ("GET", "bytes=0-279")])
        self.assertEqual(len(self.said), 1, self.said)
        self.assertRegex(self.said[0], r"^done spice/naif0012\.tls 280 B in \d+s \(\d+\.\d MB/s\) sha256=[0-9a-f]{16}$")
        self.fetch()
        self.assertEqual((self.server.seen, self.said), ([("HEAD", None)], ["skip spice/naif0012.tls (280 B already present)"]))
        # a file of another size than the server's is fetched again
        with open(os.path.join(self.dir.name, REL), "ab") as f:
            f.write(b"more")
        os.remove(os.path.join(self.dir.name, "MANIFEST.tsv"))
        self.fetch()
        self.assert_published()

    def test_a_run_reports_the_file_that_does_not_come_and_fails(self):
        fetch_data.FILES, fetch_data.SMALL = [(self.url, REL)], []
        sys.argv = ["fetch_data.py", "--data", self.dir.name, "naif0012"]
        self.server.get = lambda h: chunked(h, PAYLOAD, "middle")
        with self.failing():
            self.assertEqual(fetch_data.main(), 1)
        failed = [line for line in self.said if line.startswith("FAILED")]
        self.assertEqual(failed, ["FAILED spice/naif0012.tls: the transfer over one connection keeps failing"] * 3)
        self.assertEqual(self.files(), [])
        del self.said[:]
        self.server.get = lambda h: chunked(h, PAYLOAD)
        self.assertEqual(fetch_data.main(), 0)
        self.assert_published()
        self.assertEqual(self.said[-1], "all 1 files complete")


class Headers(unittest.TestCase):
    def test_the_end_of_an_answer_is_marked_by_its_length_its_chunks_or_its_frames(self):
        def marked(dump):
            return fetch_data.marks_its_end(fetch_data.last_response(dump))

        self.assertTrue(marked("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"))
        self.assertTrue(marked("HTTP/1.1 200 OK\r\ncontent-length: 280\r\n\r\n"))
        self.assertTrue(marked("HTTP/2 200 \r\ncontent-type: application/octet-stream\r\n\r\n"))
        # the answer after a redirect counts, and the trailers of a chunked answer are not its headers
        moved = "HTTP/1.1 302 Found\r\nLocation: /x\r\nContent-Length: 0\r\n\r\n"
        self.assertTrue(marked(moved + "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\nX-Sum: 1\r\n\r\n"))
        self.assertFalse(marked(moved + "HTTP/1.0 200 OK\r\nServer: x\r\n\r\n"))
        self.assertFalse(marked("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n"))
        self.assertFalse(marked("HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\nX-Content-Length: 5\r\n\r\n"))
        self.assertFalse(marked(""))


if __name__ == "__main__":
    unittest.main()
