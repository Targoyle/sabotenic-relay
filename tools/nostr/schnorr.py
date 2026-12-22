from btclib_libsecp256k1 import keys, ssa


def public_key(secret_key: bytes) -> bytes:
    return keys.pubkey_from_prvkey(secret_key)[1:]


def sign(message: bytes, secret_key: bytes, aux_rand: bytes | None = None) -> bytes:
    return ssa.sign(message, secret_key, aux_rand)


def verify(message: bytes, pubkey: bytes, signature: bytes) -> bool:
    try:
        return ssa.verify(message, pubkey, signature)
    except ValueError:
        return False
