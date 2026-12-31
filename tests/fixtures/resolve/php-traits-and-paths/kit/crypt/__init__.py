from kit.crypt.base import Base
try:
    from kit.crypt.a import (Aes, encrypt)
except ImportError:
    try:
        from kit.crypt.b import Aes, encrypt
    except ImportError:
        from kit.crypt.c import Aes, encrypt
