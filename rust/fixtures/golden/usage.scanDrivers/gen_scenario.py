"""Writes scenario.json: synthetic OpenCode, Kilo Code and Antigravity data (fake ids only).

Databases are lists of SQL statements; Antigravity's protobuf blobs are `X'..'` literals built
here. `python gen_scenario.py > scenario.json`
"""

import json

T = 1785585600000  # 2026-08-01T12:00:00Z
DAY = 86400000
SINCE = T - DAY


def varint(value):
    out = bytearray()
    while True:
        byte = value & 127
        value >>= 7
        if value:
            out.append(byte | 128)
        else:
            out.append(byte)
            return bytes(out)


def field(number, value):
    if isinstance(value, int):
        return varint(number * 8) + varint(value)
    if isinstance(value, str):
        value = value.encode()
    return varint(number * 8 + 2) + varint(len(value)) + value


def message(*fields):
    return b"".join(field(number, value) for number, value in fields)


def ts(ms):
    return message((1, ms // 1000), (2, (ms % 1000) * 1_000_000 + 999))


def usage(**kw):
    keys = {"model": 1, "input": 2, "output": 3, "write": 4, "read": 5, "thinking": 9, "extra": 10,
            "k11": 11, "k12": 12, "k7": 7}
    return message(*[(keys[name], value) for name, value in kw.items()])


def generation(model_id=0, name19="", name21="", usage_bytes=None, retries=(), at=None):
    data = []
    if model_id:
        data.append((3, model_id))
    if name19:
        data.append((19, name19))
    if name21:
        data.append((21, name21))
    if usage_bytes is not None:
        data.append((4, usage_bytes))
    for retry in retries:
        data.append((17, message((2, retry))))
    if at is not None:
        data.append((9, message((4, ts(at)))))
    return message((1, message(*data)))


def step(model_id=0, name12="", name8="", usage_bytes=None, retries=(), at=None, at1=None):
    model = []
    if model_id:
        model.append((1, model_id))
    if name12:
        model.append((12, name12))
    if name8:
        model.append((8, name8))
    data = []
    if model:
        data.append((24, message(*model)))
    if usage_bytes is not None:
        data.append((9, usage_bytes))
    for retry in retries:
        data.append((28, message((2, retry))))
    if at is not None:
        data.append((8, ts(at)))
    if at1 is not None:
        data.append((1, ts(at1)))
    return message(*data)


def hexlit(blob):
    return "X'" + blob.hex() + "'"


AG_SCHEMA = [
    "CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB)",
    "CREATE TABLE steps (idx INTEGER PRIMARY KEY, metadata BLOB)",
    "CREATE TABLE trajectory_metadata_blob (data BLOB)",
]


def ag_db(generations=(), steps=(), trajectory=None, schema=AG_SCHEMA):
    sql = list(schema)
    for idx, blob in generations:
        sql.append(f"INSERT INTO gen_metadata (idx, data) VALUES ({idx}, {hexlit(blob)})")
    for idx, blob in steps:
        value = "NULL" if blob is None else hexlit(blob)
        sql.append(f"INSERT INTO steps (idx, metadata) VALUES ({idx}, {value})")
    if trajectory is not None:
        sql.append(f"INSERT INTO trajectory_metadata_blob (data) VALUES ({hexlit(trajectory)})")
    return sql


def j(value):
    return json.dumps(value, separators=(",", ":")).replace("'", "''")


OC_SCHEMA = [
    "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT)",
    "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT)",
    "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, fork_session_id TEXT, time_created INTEGER, fork_boundary TEXT)",
]


def oc_message(id, session, created, data, table="message", type_=None, seq=None):
    if table == "message":
        return f"INSERT INTO message VALUES ('{id}', '{session}', {created}, {created}, '{j(data)}')"
    return (f"INSERT INTO session_message VALUES ('{id}', '{session}', '{type_}', {seq}, {created}, "
            f"{created}, '{j(data)}')")


def tokens(input=0, output=0, reasoning=0, read=0, write=0):
    return {"input": input, "output": output, "reasoning": reasoning, "cache": {"read": read, "write": write}}


opencode_main = OC_SCHEMA + [
    oc_message("msg_1", "ses_a", T, {"role": "assistant", "model": {"id": "fake-model-1", "providerID": "fakeco"},
                                      "tokens": tokens(100, 20, 5, 30, 4), "cost": 0.25, "time": {"created": T}}),
    oc_message("msg_2", "ses_a", T + 1000, {"role": "assistant", "modelID": "fake-go-model", "providerID": "opencode-go",
                                             "tokens": tokens(10, 2), "cost": 0, "time": {"created": T + 1000}}),
    oc_message("msg_3", "ses_a", T + 2000, {"role": "assistant", "model": {"modelID": "big-pickle-free", "providerID": "opencode"},
                                             "tokens": tokens(7, 3), "cost": 0, "time": {"created": T + 2000}}),
    oc_message("msg_4", "ses_a", T + 3000, {"role": "user", "modelID": "fake-model-1", "tokens": tokens(9, 9)}),
    oc_message("msg_5", "ses_a", T + 4000, {"role": "assistant", "modelID": "fake-model-1", "tokens": tokens(0, 0),
                                             "time": {"created": T + 4000}}),
    oc_message("msg_6", "ses_b", T + 5000, {"role": "assistant", "modelID": "fake-model-2", "tokens": tokens(3, 4),
                                             "time": {}}),
    oc_message("msg_7", "ses_b", T + 6000, {"role": "assistant", "modelID": "fake-model-2", "tokens": tokens(3, 4),
                                             "time": {"created": "soon"}}),
    oc_message("msg_8", "ses_b", SINCE - 5000, {"role": "assistant", "modelID": "fake-model-2", "tokens": tokens(1, 1),
                                                 "time": {"created": SINCE - 5000}}),
    oc_message("msg_9", "ses_b", T + 7000, {"modelID": "fake-model-2", "tokens": tokens(2, 2), "cost": "1",
                                             "time": {"created": T + 7000}}),
    "INSERT INTO message VALUES ('msg_10', 'ses_b', 1785585608000, 1785585608000, 'not json')",
    oc_message("msg_11", "ses_c", T + 9000, {"role": "assistant", "modelID": "fake-model-2", "tokens": tokens(5, 5),
                                              "cost": -1, "time": {"created": T + 9000}, "sessionID": "ignored"}),
    # session_message: assistant and compaction rows count, a user row does not.
    oc_message("sm_1", "ses_p", T + 100, {"role": "assistant", "modelID": "fake-model-3", "tokens": tokens(11, 1),
                                           "time": {"created": T + 100}}, "session_message", "assistant", 1),
    oc_message("sm_2", "ses_p", T + 200, {"role": "assistant", "modelID": "fake-model-3", "tokens": tokens(12, 1),
                                           "time": {"created": T + 200}}, "session_message", "assistant", 2),
    oc_message("sm_3", "ses_p", T + 300, {"modelID": "fake-model-3", "tokens": tokens(13, 1),
                                           "time": {"created": T + 300}}, "session_message", "compaction", 3),
    oc_message("sm_4", "ses_p", T + 400, {"role": "user", "modelID": "fake-model-3", "tokens": tokens(14, 1),
                                           "time": {"created": T + 400}}, "session_message", "user", 4),
    # A fork of ses_p through sm_2: copies of seq 1 and 2 under new ids, then its own seq 3.
    "INSERT INTO session_v2 VALUES ('ses_f', 'ses_p', 1785585600250, '{\"type\":\"through\",\"messageID\":\"sm_2\"}')",
    "INSERT INTO session_v2 VALUES ('ses_p', NULL, 1785585600000, NULL)",
    oc_message("fm_1", "ses_f", T + 100, {"role": "assistant", "modelID": "fake-model-3", "tokens": tokens(11, 1),
                                           "time": {"created": T + 100}}, "session_message", "assistant", 1),
    oc_message("fm_2", "ses_f", T + 200, {"role": "assistant", "modelID": "fake-model-3", "tokens": tokens(12, 1),
                                           "time": {"created": T + 200}}, "session_message", "assistant", 2),
    oc_message("fm_3", "ses_f", T + 500, {"role": "assistant", "modelID": "fake-model-3", "tokens": tokens(15, 1),
                                           "time": {"created": T + 500}}, "session_message", "assistant", 3),
]

opencode_other = [
    "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT)",
    f"INSERT INTO message VALUES ('msg_1', 'ses_a', {T}, '{j({'role': 'assistant', 'modelID': 'fake-model-1', 'tokens': tokens(1, 1), 'time': {'created': T}})}')",
    f"INSERT INTO message VALUES ('msg_20', 'ses_d', {T + 20}, '{j({'role': 'assistant', 'modelID': 'fake-model-1', 'tokens': tokens(1, 1), 'time': {'created': T + 20}})}')",
]


def other_db(id):
    return [
        "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT)",
        f"INSERT INTO message VALUES ('{id}', 'ses_o', {T}, '{j({'role': 'assistant', 'modelID': 'fake-model-1', 'tokens': tokens(1, 2), 'time': {'created': T}})}')",
    ]


no_time_column = [
    "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT)",
    f"INSERT INTO message VALUES ('nt_1', 'ses_n', '{j({'role': 'assistant', 'modelID': 'fake-model-1', 'tokens': tokens(4, 4), 'time': {'created': T}})}')",
    f"INSERT INTO message VALUES ('nt_2', 'ses_n', '{j({'role': 'assistant', 'modelID': 'fake-model-1', 'tokens': tokens(4, 4)})}')",
]

legacy = {
    "oc1/storage/message/ses_l/leg_1.json": {"content": json.dumps({"role": "assistant", "modelID": "fake-model-1", "sessionID": "ses_l", "tokens": tokens(6, 6), "time": {"created": T + 50}}), "mtime": T + 60},
    "oc1/storage/message/ses_l/leg_old.json": {"content": json.dumps({"role": "assistant", "modelID": "fake-model-1", "sessionID": "ses_l", "tokens": tokens(6, 6), "time": {"created": T + 50}}), "mtime": SINCE - DAY},
    "oc1/storage/message/ses_l/msg_1.json": {"content": json.dumps({"role": "assistant", "modelID": "fake-model-1", "sessionID": "ses_l", "tokens": tokens(6, 6), "time": {"created": T + 50}}), "mtime": T + 60},
    "oc1/storage/message/ses_l/broken.json": {"content": "{", "mtime": T + 60},
    "oc1/storage/message/ses_l/notes.txt": {"content": "x", "mtime": T + 60},
    "oc1/storage/message/ses_m/deeper/leg_2.json": {"content": "\ufeff" + json.dumps({"role": "assistant", "model": {"id": "fake-model-4", "providerID": "opencode-go"}, "sessionID": "ses_m", "tokens": tokens(1, 0, 0, 0, 9), "cost": 0.5, "time": {"created": T + 70}}), "mtime": T + 80},
    "oc3/storage/message/ses_z/leg_3.json": {"content": json.dumps({"role": "assistant", "modelID": "fake-model-5", "sessionID": "ses_z", "tokens": tokens(2, 2), "time": {"created": T + 90}}), "mtime": T + 90},
    "oc3/storage/message/ses_z/leg_old.json": {"content": json.dumps({"role": "assistant", "modelID": "fake-model-5", "sessionID": "ses_z", "tokens": tokens(2, 2), "time": {"created": T + 90}}), "mtime": SINCE - DAY},
}

kilo_main = [
    "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT)",
    f"INSERT INTO message VALUES ('k_2', 'kses', {T + 10}, '{j({'role': 'assistant', 'modelID': 'kilo/fake:free', 'tokens': tokens(5, 5), 'cost': 0, 'time': {'created': T + 10}})}')",
    f"INSERT INTO message VALUES ('k_1', 'kses', {T}, '{j({'role': 'assistant', 'model': {'id': 'ref-model'}, 'modelID': 'fake-paid', 'tokens': tokens(5, 5, 2, 1, 1), 'cost': 0, 'time': {'created': T}})}')",
    f"INSERT INTO message VALUES ('k_3', 'kses', {T + 20}, '{j({'role': 'assistant', 'model': {'id': 'ref-model'}, 'tokens': tokens(5, 5), 'cost': 0.1})}')",
    f"INSERT INTO message VALUES ('k_4', 'kses', {T + 30}, '{j({'role': 'user', 'modelID': 'fake-paid', 'tokens': tokens(5, 5)})}')",
    f"INSERT INTO message VALUES ('k_5', 'kses', {SINCE - 1}, '{j({'role': 'assistant', 'modelID': 'fake-paid', 'tokens': tokens(5, 5)})}')",
    f"INSERT INTO message VALUES ('k_6', 'kses', {T + 40}, '{j({'role': 'assistant', 'modelID': 'fake-paid', 'tokens': tokens(5, 5), 'time': {'created': T + 41}})}')",
]

TA = T + 10_000
conv1 = ag_db(
    generations=[
        (0, generation(1036, "Gemini 3.1 Pro (High)", "", usage(model=1036, input=100, output=50, read=10, k11="req-a"), at=TA)),
        (1, generation(281, "Claude 4.5 Sonnet", "model_placeholder", usage(input=5, output=5, k12="resp-b"),
                       retries=[usage(model=999, input=7, output=1)], at=TA + 1000)),
        (2, generation(290, "claude-opus-4", "", usage(input=1, output=1), at=TA + 2000)),
    ],
    steps=[
        (0, step(1036, "model_placeholder", "", usage(input=100, output=60, thinking=20, extra=5, k11="req-a"), at=TA + 500)),
        (1, None),
        (2, step(0, "", "", usage(input=3, output=3), at1=TA + 3000)),
        (3, step(0, "", "", usage(model=312, input=4, output=4))),
        (4, step(0, "", "", usage())),
        (5, step(0, "", "", usage(input=9, output=9), at=SINCE - 1000)),
        (6, step(1, "", "", usage(model=290, input=2, output=2, k7="trace-c"), at=TA + 4000)),
    ],
    trajectory=message((2, ts(TA + 9000))),
)
conv2 = ag_db(
    steps=[
        (0, step(0, "", "", usage(input=50, output=70, read=40, k11="req-a"), at=TA + 400)),
        (1, step(1036, "", "", usage(input=8, output=8), at=TA + 600)),
        (2, step(290, "Claude Opus 4 (Thinking)", "", usage(input=2, output=2), at=TA + 700)),
        (3, step(0, "", "", usage(input=1, output=1, k7="trace-c"), at=TA + 3500)),
    ],
    schema=["CREATE TABLE steps (idx INTEGER PRIMARY KEY, metadata BLOB)"],
)
conv4 = ag_db(steps=[(0, step(0, "Gemini 3 Flash Agent", "", usage(input=6, output=6)))],
              schema=["CREATE TABLE steps (idx INTEGER PRIMARY KEY, metadata BLOB)"])
bad = ag_db(generations=[(0, b"\x0b\x01")], schema=["CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB)"])
summaries = ["CREATE TABLE conversation_summaries (id TEXT)"]

scenario = {
    "sinceMs": SINCE,
    "databases": {
        "oc1/opencode.db": opencode_main,
        "oc1/opencode-B.db": other_db("b_1"),
        "oc1/opencode-a.db": opencode_other,
        "oc1/opencode-1.db": other_db("one_1"),
        "oc1/opencode_x.db": other_db("x_1"),
        "oc1/opencode-nt.db": no_time_column,
        "kilo1/kilo.db": kilo_main,
        "kilo1/kilo-old.db": ["CREATE TABLE other (id TEXT)"],
        "ag1/conversations/conv1.db": conv1,
        "ag1/conversations/sub/conv2.db": conv2,
        "ag1/conversations/summaries.db": summaries,
        "ag1/conversations/bad.db": bad,
        "ag2/conv4.db": conv4,
    },
    "files": {
        "oc1/storage/message/ses_l/leg_1.json": legacy["oc1/storage/message/ses_l/leg_1.json"],
        **legacy,
        "oc2/opencode-junk.db": {"content": "not a database", "mtime": T},
        "ag1/conversations/readme.txt": {"content": "x", "mtime": T},
        "ag2/conv4.db": {"mtime": T - 3000},
    },
    "opencode": [
        {"OPENCODE_DATA_DIR": "<root>/oc1, <root>/missing ,<root>/oc2,<root>/oc3"},
        {"XDG_DATA_HOME": "<root>/xdg"},
        {"XDG_DATA_HOME": "relative/xdg"},
    ],
    "kilo": [{"KILO_DATA_DIR": "<root>/kilo1,<root>/oc1"}, {}],
    "antigravity": ["ag1", "ag2", "missing-ag"],
}
print(json.dumps(scenario, indent=1))
