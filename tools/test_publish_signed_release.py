"""A release must be rebuilt with the key that authenticates its updates."""
import base64
import unittest
import publish_signed_release as release

class SourceKeyTests(unittest.TestCase):
    def encoded(self, key):
        return {'encoding':'base64', 'content':base64.b64encode((key+'\n').encode()).decode()}

    def test_accepts_the_key_compiled_into_the_release(self):
        release.verify_source_key(self.encoded(release.PUBLIC_KEY))

    def test_rejects_a_release_built_with_the_previous_identity(self):
        previous=(release.ROOT/'packaging/update-public-key-v1.hex').read_text().strip()
        with self.assertRaisesRegex(RuntimeError,'different update key'):
            release.verify_source_key(self.encoded(previous))

    def test_rejects_unexpected_encoding(self):
        with self.assertRaisesRegex(RuntimeError,'encoding'):
            release.verify_source_key({'encoding':'utf-8','content':release.PUBLIC_KEY})

if __name__=='__main__':
    unittest.main()
