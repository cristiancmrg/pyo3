import gc
import importlib.machinery
import os
import sys
import threading
import types
import weakref

import state_checks

extension_dir = os.environ.get("PYO3_TEST_OWN_GIL_EXTENSION_DIR")
if extension_dir:
    sys.path.insert(0, extension_dir)
import owned_state

if extension_dir:
    assert isinstance(owned_state.__loader__, importlib.machinery.ExtensionFileLoader)
    assert os.path.samefile(os.path.dirname(owned_state.__file__), extension_dir)
else:
    assert owned_state.__spec__.origin == "built-in"

assert state_checks.wrapped_identity(), "direct construction lost the local module"
try:
    state_checks.read_probe_state(owned_state)
except TypeError as error:
    assert "specified own-GIL module" in str(error)
else:
    raise AssertionError("one extension accepted another extension's native storage")

if hasattr(state_checks, "panic_in_factory"):
    try:
        state_checks.panic_in_factory()
    except BaseException as error:
        assert type(error) is BaseException and str(error) == "test factory unwound"
    else:
        raise AssertionError("lost a Rust panic during initialization")
    assert state_checks.read_probe_state(state_checks) is None, "panic blocked retry"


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


def check_competing_factory(module):
    entered = threading.Event()
    finish = threading.Event()
    result = []

    def factory():
        entered.set()
        assert finish.wait(10), "test did not release the first factory"
        return Value()

    thread = threading.Thread(target=lambda: result.append(module.get_or_init(factory)))
    thread.start()
    try:
        assert entered.wait(10), "first factory did not start"
        try:
            module.get_or_init(unexpected_call)
        except RuntimeError as error:
            assert str(error) == "module value is being initialized"
        else:
            raise AssertionError("a second caller initialized a busy module")
    finally:
        finish.set()
        thread.join(10)
    assert not thread.is_alive(), "factory thread did not finish"
    assert len(result) == 1 and module.get_or_init(unexpected_call) is result[0]


def check_collection():
    # Create a second module instance while the original is still alive.
    del sys.modules["owned_state"]
    try:
        # The real initializer imports its default factory from this interpreter.
        # Remove it for one import and check retry after a partly executed module.
        state_type = types.SimpleNamespace
        del types.SimpleNamespace
        try:
            try:
                import owned_state as failed_module
            except AttributeError as error:
                assert "SimpleNamespace" in str(error)
            else:
                raise AssertionError("the extension's failing initializer succeeded")
            assert "owned_state" not in sys.modules, "failed import left a cache entry"
        finally:
            types.SimpleNamespace = state_type

        import owned_state as other

        assert other is not owned_state
        assert other.State is state_type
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

        del sys.modules["owned_state"]
        import owned_state as default

        assert type(default.get_or_init()) is state_type
        assert default.get_or_init() is default.get_or_init(unexpected_call)

        del sys.modules["owned_state"]
        import owned_state as busy

        check_competing_factory(busy)
    finally:
        sys.modules["owned_state"] = owned_state
