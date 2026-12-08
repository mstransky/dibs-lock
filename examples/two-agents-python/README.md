# Two agents, one record (Python)

A 70-line demo of the problem Dibs is for. Two "agents" each read a record, think for half a second and write it back
with their own field added. There is no LLM: the sleep stands in for a model call or a slow tool.

```sh
python demo.py          # without Dibs: the later write erases the earlier one
```

With Dibs (start a server first, see [deploy.md](../../docs/deploy.md); `dibsd --dev` is enough here):

```sh
dibsd --dev --listen 127.0.0.1:7878 &
pip install dibs-lock          # or, from a checkout: pip install -e ../../sdk/python
python demo.py --dibs   # the second agent waits its turn: both edits survive
```

The whole change is one line around the edit: `with dibs.hold("report/42", actor=name): ...`.

What this does **not** show: Dibs never decides whether an edit is correct. Your own write should still carry a
version check ([ADR 0003](../../docs/decisions/0003-report-not-gatekeep.md)).
