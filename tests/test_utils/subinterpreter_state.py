import gc
import sys
import weakref

import owned_state


class Value:
    pass


def unexpected_call():
    raise AssertionError("factory ran again for an initialized module")


def remember(label):
    global original
    calls = []

    def fail():
        raise ValueError("factory failed")

    try:
        owned_state.get_or_init(fail)
    except ValueError as error:
        assert str(error) == "factory failed"
    else:
        raise AssertionError("fresh module already had a value")

    def recursive():
        return owned_state.get_or_init(unexpected_call)

    try:
        owned_state.get_or_init(recursive)
    except RuntimeError as error:
        assert str(error) == "module value is being initialized"
    else:
        raise AssertionError("recursive initialization succeeded")

    def create():
        calls.append(label)
        value = Value()
        value.label = label
        return value

    original = owned_state.get_or_init(create)
    assert owned_state.get_or_init(create) is original
    assert calls == [label], "expected one successful initialization"


def check(label):
    import owned_state as again

    assert again is owned_state, "ordinary reimport replaced the module"
    value = again.get_or_init(unexpected_call)
    assert value is original, "the interpreter lost its original object"
    assert value.label == label, "another module instance changed the value"


def check_collection():
    # Create a second module instance while the original is still alive.
    del sys.modules["owned_state"]
    try:
        import owned_state as other

        assert other is not owned_state
        value = other.get_or_init(Value)
        assert value is not original, "two module instances shared state"
        module_ref = weakref.ref(other)
        value_ref = weakref.ref(value)
        del value
        gc.collect()
        assert value_ref() is not None, "module failed to retain its value"
        assert other.get_or_init(unexpected_call) is value_ref()
        value_ref().owner = other  # module -> native state -> value -> module
        del sys.modules["owned_state"], other
        gc.collect()
        assert module_ref() is None, "the collector could not release the module"
        assert value_ref() is None, "the module kept its value alive"

        import owned_state as empty

        assert empty.get_or_init(lambda: None) is None
        assert empty.get_or_init(unexpected_call) is None, "None must be cacheable"
    finally:
        sys.modules["owned_state"] = owned_state
