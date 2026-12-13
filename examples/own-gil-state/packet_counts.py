"""Keep a packet table in each interpreter's owned_state module (CPython 3.14)."""

from concurrent import interpreters
from contextlib import closing


# ANCHOR: receive
def receive(packet_id, value):
    import owned_state

    packets = owned_state.get_or_init(dict)
    packets[packet_id] = value
# ANCHOR_END: receive


def count():
    import owned_state

    return len(owned_state.get_or_init(dict))


def check_counts(stage, node_a, node_b, expected):
    counts = (node_a.call(count), node_b.call(count))
    if counts != expected:
        raise AssertionError(f"{stage}: expected {expected}, got {counts}")
    print(f"{stage}: A has {counts[0]} and B has {counts[1]}.")


def main():
    with closing(interpreters.create()) as node_b:
        with closing(interpreters.create()) as node_a:
            node_a.call(receive, 1, 21)
            node_b.call(receive, 1, 7)
            node_b.call(receive, 2, 13)
            check_counts("Packet counts before restart", node_a, node_b, (1, 2))

        with closing(interpreters.create()) as node_a:
            check_counts("Packet counts after A restarts", node_a, node_b, (0, 2))
            node_a.call(receive, 1, 42)
            node_b.call(receive, 3, 19)
            check_counts("Packet counts after the next delivery", node_a, node_b, (1, 3))


if __name__ == "__main__":
    main()
