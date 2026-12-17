"""One task, several records: move money between two accounts without a deadlock.

No LLM and no database: the "accounts" are a dict. Needs a running `dibsd --dev` and the Python SDK
(`pip install -e sdk/python` from the repository root).

    dibsd --dev --listen 127.0.0.1:7878 &
    python demo.py
"""
import argparse

import dibs_lock as dibs

accounts = {"account/a": 100, "account/b": 50}


def transfer(client, src, dst, amount):
    # All or nothing, in sorted key order, never waiting: two transfers in opposite directions cannot deadlock.
    with client.guard_all([src, dst]):
        # Your own version-checked write goes here (Dibs never decides correctness).
        accounts[src] -= amount
        accounts[dst] += amount


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--endpoint", default="127.0.0.1:7878")
    args = ap.parse_args()

    alice = dibs.Client(args.endpoint, actor=dibs.Actor("alice"))
    bob = dibs.Client(args.endpoint, actor=dibs.Actor("bob"))

    transfer(alice, "account/a", "account/b", 30)
    print("alice moved 30 from a to b:", accounts)

    # Bob holds one of the two accounts, so Alice's next transfer holds nothing and learns who is in the way.
    with bob.hold("account/b"):
        try:
            transfer(alice, "account/a", "account/b", 10)
        except dibs.DibsBusyAll as e:
            for b in e.blocked:
                print(f"alice must wait: {b.key} is held by {b.owner.id} (about {b.expires_in_ms // 1000} s left)")
    assert accounts == {"account/a": 70, "account/b": 80}, accounts

    transfer(alice, "account/a", "account/b", 10)
    print("bob let go, alice moved 10 more:", accounts)
    alice.close()
    bob.close()


if __name__ == "__main__":
    main()
