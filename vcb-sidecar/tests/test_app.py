import base64
import sys
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import app  # noqa: E402

FIXTURE = Path(__file__).with_name("captcha_91136.jpg").read_bytes()


class SidecarTest(unittest.TestCase):
    def setUp(self):
        self.client = app.app.test_client()

    def test_solve_real_captcha(self):
        self.assertEqual(app.solve(FIXTURE), "91136")

    def test_resolver_contract(self):
        r = self.client.post("/resolver", data={"body": base64.b64encode(FIXTURE).decode()})
        self.assertEqual(r.get_data(as_text=True), "OK|91136")

    def test_resolver_rejects_garbage(self):
        r = self.client.post("/resolver", data={"body": "not-base64!"})
        self.assertEqual(r.status_code, 400)
        self.assertTrue(r.get_data(as_text=True).startswith("ERROR|"))

    def test_relay_refuses_foreign_paths(self):
        for path in ["https://evil.com/x", "//evil.com/x", "/a/../b", "", "/a?b=1"]:
            r = self.client.post("/relay", json={"path": path, "json": {}})
            self.assertEqual(r.status_code, 400, path)

    def test_relay_only_forwards_whitelisted_headers(self):
        fake = mock.MagicMock(status_code=200, content=b'{"d":"","k":""}', headers={"content-type": "application/json"})
        sess = mock.MagicMock()
        sess.__enter__.return_value.post.return_value = fake
        with mock.patch.object(app, "session", return_value=sess):
            r = self.client.post(
                "/relay",
                json={"path": "/bank-service/v1/transaction-history", "headers": {"X-Lim-ID": "a", "Cookie": "x", "Host": "evil"}, "json": {"d": 1}},
            )
        self.assertEqual(r.status_code, 200)
        url = sess.__enter__.return_value.post.call_args.args[0]
        headers = sess.__enter__.return_value.post.call_args.kwargs["headers"]
        self.assertEqual(url, "https://digiapp.vietcombank.com.vn/bank-service/v1/transaction-history")
        self.assertIn("X-Lim-ID", headers)
        self.assertNotIn("Cookie", headers)
        self.assertNotIn("Host", headers)

    def test_captcha_token_validated(self):
        self.assertEqual(self.client.get("/captcha/abc$").status_code, 400)


if __name__ == "__main__":
    unittest.main()
