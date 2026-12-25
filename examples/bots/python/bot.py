"""A bot in Python: hermes-bot run --program "python bot.py"

hermes-bot does the signing in and the encryption, and speaks JSON lines with this program:
one object a line, in both directions. All of it is in docs/bots.md. Print only through say().
"""

import json
import sys
import threading

lock = threading.Lock()
waiting = {}
numbers = iter(range(1, 1 << 53))


def say(message):
    with lock:
        sys.stdout.write(json.dumps(message) + "\n")
        sys.stdout.flush()


def ask(what, **data):
    """Has hermes-bot do something, and waits until it is done."""
    number, done = next(numbers), threading.Event()
    waiting[number] = answer = {"done": done}
    say({"t": "bot", "request": number, "what": what, "data": data})
    done.wait()
    del waiting[number]
    if answer.get("error"):
        raise RuntimeError(answer["error"])
    return answer.get("data")


def command(call):
    if call["name"] == "count":
        text = call["options"]["text"]
        more = [{"kind": "button", "id": "again", "label": "Thanks"}]
        words = len(text.split())
        ask("post", at=call["at"], text=f"{words} words, {len(text)} characters", buttons=more)


def press(what):
    ask("whisper", at=what["at"], text=f"You're welcome, {what['user']['name']}!")


def mention(message):
    ask("post", at=message["at"], text=f"You said: {message['text']}")


HANDLERS = {"command": command, "press": press, "mention": mention, "message": mention}


def handle(message):
    error = None
    try:
        handler = HANDLERS.get(message["what"])
        if handler:
            handler(message["data"])
    except Exception as err:  # Whoever asked hears that something went wrong.
        error = f"{type(err).__name__}: {err}"
    say({"t": "done", "id": message["id"], "error": error})


def main():
    sys.stdin.reconfigure(encoding="utf-8")
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    text = {"name": "text", "description": "What to count", "required": True}
    count = {"name": "count", "description": "Counts words", "options": [text]}
    for line in sys.stdin:
        message = json.loads(line)
        if message["t"] == "start":
            say({"t": "bot", "what": "command", "data": count})
            say({"t": "ready"})
        elif message["t"] == "call":
            threading.Thread(target=handle, args=(message,), daemon=True).start()
        elif message["t"] == "reply" and message["request"] in waiting:
            answer = waiting[message["request"]]
            answer.update(error=message.get("error"), data=message.get("data"))
            answer["done"].set()


main()
