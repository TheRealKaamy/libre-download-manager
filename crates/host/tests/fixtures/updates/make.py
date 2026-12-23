"""Make the updater test files: a test key and minisign signatures.

    python3 -I make.py

minisign's format, made with openssl (Ed25519) and BLAKE2b-512, so minisign
itself isn't needed. Each run makes new keys; their secret halves are thrown
away, so these files can only ever sign test data.

- test-key.pub: the key the tests trust
- other-key.pub: a key they don't
- update.json and update.json.minisig: a release newer than 0.1.0. Its package
  "test" is fine; the file of "test-damaged" isn't the one its checksum is for
"""

import base64
import hashlib
import os
import pathlib
import subprocess
import tempfile

HERE = pathlib.Path(__file__).resolve().parent

# testsrv makes these files up: 2 MiB from a seed. The checksum is that of seed 7
# (`sha256sum` of the address below, with `just srv` running).
FILE = "/file/ldm-0.2.0.pkg?size=2MiB&seed="
SHA256 = "317a10950a373959048fa1823179678caf3447ecf3716e2ae3317c384cf2a9cb"

UPDATE_JSON = f"""{{
  "version": "0.2.0",
  "date": "2027-01-10",
  "notes": "notes.html",
  "summary": ["Downloads resume faster.", "The menu bar follows the pointer."],
  "packages": {{
    "test": {{"url": "{FILE}7", "size": 2097152, "sha256": "{SHA256}"}},
    "test-damaged": {{"url": "{FILE}8", "size": 2097152, "sha256": "{SHA256}"}}
  }}
}}
""".encode()


def openssl(*args, data=None):
    return subprocess.run(["openssl", *args], input=data, capture_output=True, check=True).stdout


class Key:
    def __init__(self, folder):
        self.pem = os.path.join(folder, f"{os.urandom(4).hex()}.pem")
        openssl("genpkey", "-algorithm", "ed25519", "-out", self.pem)
        self.public = openssl("pkey", "-in", self.pem, "-pubout", "-outform", "DER")[-32:]
        self.number = os.urandom(8)

    def sign_raw(self, message, folder):
        path = os.path.join(folder, "message")
        with open(path, "wb") as f:
            f.write(message)
        return openssl("pkeyutl", "-sign", "-inkey", self.pem, "-rawin", "-in", path)

    def public_file(self):
        key_id = self.number[::-1].hex().upper()
        body = base64.b64encode(b"Ed" + self.number + self.public).decode()
        return f"untrusted comment: minisign public key {key_id} (LDM tests only)\n{body}\n"

    def signature_file(self, data, trusted, folder):
        digest = hashlib.blake2b(data, digest_size=64).digest()
        sig = self.sign_raw(digest, folder)
        whole = self.sign_raw(sig + trusted.encode(), folder)
        return (
            "untrusted comment: signature from the LDM test key\n"
            + base64.b64encode(b"ED" + self.number + sig).decode()
            + f"\ntrusted comment: {trusted}\n"
            + base64.b64encode(whole).decode()
            + "\n"
        )


def main():
    with tempfile.TemporaryDirectory() as folder:
        trusted, other = Key(folder), Key(folder)
        (HERE / "test-key.pub").write_text(trusted.public_file())
        (HERE / "other-key.pub").write_text(other.public_file())
        (HERE / "update.json").write_bytes(UPDATE_JSON)
        sig = trusted.signature_file(UPDATE_JSON, "file:update.json", folder)
        (HERE / "update.json.minisig").write_text(sig)


main()
