"""Extract RFC 8439 Appendix A test vectors into a line-oriented text file.

Usage: python3 -I extract_rfc8439.py rfc8439.txt > rfc8439-appendix-a.txt
Each vector is a block of `field = value` lines; hex values are lowercase.
"""
import hashlib, re, sys

src = open(sys.argv[1], 'rb').read()
lines = src.decode().splitlines()
start = next(i for i, l in enumerate(lines) if l.startswith('A.1.  The ChaCha20 Block Functions'))
end = next(i for i, l in enumerate(lines) if l.startswith('Appendix B.'))
section = None
vectors = []
cur = None
label = None
offset_hex = re.compile(r'^\s*\d{3}\s{2}((?:[0-9a-f]{2} )*[0-9a-f]{2})')
colon_hex = re.compile(r'^\s*((?:[0-9a-f]{2}:)+[0-9a-f]{2}:?)\s*$')
upper_hex = re.compile(r'^\s+((?:[0-9A-F]{2} )*[0-9A-F]{2})\s*$')
labels = {
    'key': 'key', 'the chacha20 key': 'key', 'one-time poly1305 key': 'key', 'r': 'r', 's': 's',
    'nonce': 'nonce', 'the nonce': 'nonce', 'keystream': 'keystream', 'plaintext': 'plaintext',
    'ciphertext': 'ciphertext', 'text to mac': 'msg', 'data': 'msg', 'tag': 'tag',
    'poly1305 one-time key': 'otk', 'the aad': 'aad', 'received tag': 'tag',
}
for raw in lines[start:end]:
    if raw.startswith('RFC 8439') or raw.startswith('Nir & Langley'):
        continue
    m = re.match(r'^(A\.\d)\.', raw)
    if m:
        section = m.group(1)
        if section == 'A.5':
            cur = {'section': 'A.5', 'vector': '1'}
            vectors.append(cur)
        continue
    m = re.match(r'^\s*Test Vector #(\d+)', raw)
    if m:
        cur = {'section': section, 'vector': m.group(1)}
        vectors.append(cur)
        label = None
        continue
    if cur is None:
        continue
    m = re.match(r'^\s*(Initial )?Block Counter = (\d+)', raw)
    if m:
        cur['counter'] = m.group(2)
        continue
    stripped = raw.strip().rstrip(':').lower()
    if stripped in labels:
        label = labels[stripped]
        if section == 'A.5' and label == 'plaintext' and 'plaintext' in cur:
            label = None
        continue
    if raw.strip().endswith(':'):
        label = None
        continue
    for pat in (offset_hex, colon_hex, upper_hex):
        m = pat.match(raw)
        if m and label:
            hexs = re.sub(r'[^0-9a-fA-F]', '', m.group(1)).lower()
            if section == 'A.5' and label in ('keystream',):
                break
            cur[label] = cur.get(label, '') + hexs
            break
    else:
        if raw.strip() and not raw.startswith('  ') and label and section != 'A.5':
            pass
print('# RFC 8439 Appendix A test vectors, extracted by extract_rfc8439.py.')
print('# Source: https://www.rfc-editor.org/rfc/rfc8439.txt sha256=' + hashlib.sha256(src).hexdigest())
for v in vectors:
    print()
    for k in ('section', 'vector', 'counter', 'key', 'r', 's', 'nonce', 'aad', 'keystream', 'otk', 'plaintext', 'ciphertext', 'msg', 'tag'):
        if k in v:
            print(f'{k} = {v[k]}')
