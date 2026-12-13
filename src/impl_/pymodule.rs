// TODO https://github.com/PyO3/pyo3/issues/5487
#![allow(clippy::undocumented_unsafe_blocks)]

//! Implementation details of `#[pymodule]` which need to be accessible from proc-macro generated code.
#[allow(unused_imports, reason = "conditionally used")]
use crate::platform::prelude::*;
use core::{
    cell::UnsafeCell,
    ffi::CStr,
    ffi::{c_int, c_void},
    marker::PhantomData,
};

#[cfg(all(
    not(any(PyPy, GraalPy)),
    not(all(windows, Py_LIMITED_API, not(Py_3_10))),
))]
use core::sync::atomic::Ordering;

#[cfg(all(
    not(any(PyPy, GraalPy)),
    not(all(windows, Py_LIMITED_API, not(Py_3_10))),
    target_has_atomic = "64",
))]
use core::sync::atomic::AtomicI64;
#[cfg(all(
    not(any(PyPy, GraalPy)),
    not(all(windows, Py_LIMITED_API, not(Py_3_10))),
    not(target_has_atomic = "64"),
))]
use portable_atomic::AtomicI64;

#[cfg(all(windows, Py_LIMITED_API, not(Py_3_10), not(any(PyPy, GraalPy))))]
use crate::exceptions::PyImportError;
use crate::ffi_ptr_ext::FfiPtrExt;
#[cfg(any(not(all(Py_LIMITED_API, Py_GIL_DISABLED)), Py_3_15))]
use crate::internal_tricks::array_ptr_as_mut;
use crate::prelude::PyTypeMethods;
use crate::{
    Bound, PyClass, PyErr, PyResult, PyTypeInfo, ffi,
    impl_::pyfunction::PyFunctionDef,
    types::{PyModule, PyModuleMethods},
};
use crate::{
    Py, Python,
    sync::PyOnceLock,
    types::{PyDict, any::PyAnyMethods, dict::PyDictMethods},
};
use crate::{err, py_result_ext::PyResultExt};

/// `Sync` wrapper of `ffi::PyModuleDef`.
pub struct ModuleDef {
    // wrapped in UnsafeCell so that Rust compiler treats this as interior mutability
    #[cfg(not(all(Py_LIMITED_API, Py_GIL_DISABLED)))]
    ffi_def: UnsafeCell<ffi::PyModuleDef>,
    name: &'static CStr,
    own_gil: bool,
    #[cfg(Py_3_15)]
    slots: &'static PyModuleSlots,
    /// Interpreter ID where module was initialized (not applicable on PyPy).
    #[cfg(all(
        not(any(PyPy, GraalPy)),
        not(all(windows, Py_LIMITED_API, not(Py_3_10)))
    ))]
    interpreter: AtomicI64,
    /// Initialized module object, cached to avoid reinitialization.
    module: PyOnceLock<Py<PyModule>>,
}

unsafe impl Sync for ModuleDef {}

impl ModuleDef {
    /// Make new module definition with given module name.
    pub const fn new(
        name: &'static CStr,
        doc: &'static CStr,
        slots: &'static PrimaryModuleSlots,
        secondary_slots: &'static SecondaryModuleSlots,
    ) -> Self {
        // This is only used in PyO3 for append_to_inittab on Python 3.15 and newer.
        // There could also be other tools that need the legacy init hook.
        #[cfg(not(all(Py_LIMITED_API, Py_GIL_DISABLED)))]
        let ffi_def = UnsafeCell::new(ffi::PyModuleDef {
            m_base: ffi::PyModuleDef_HEAD_INIT,
            m_name: name.as_ptr(),
            m_doc: doc.as_ptr(),
            m_size: 0,
            m_methods: core::ptr::null_mut(),
            m_slots: array_ptr_as_mut({
                cfg_select! {
                    Py_3_15 => secondary_slots.0.get(),
                    _ => slots.0.get(),
                }
            }),
            m_traverse: None,
            m_clear: None,
            m_free: None,
        });

        #[cfg(any(not(Py_3_15), all(Py_LIMITED_API, Py_GIL_DISABLED)))]
        let _ = secondary_slots;
        #[cfg(all(Py_LIMITED_API, Py_GIL_DISABLED))]
        let _ = doc;

        ModuleDef {
            #[cfg(not(all(Py_LIMITED_API, Py_GIL_DISABLED)))]
            ffi_def,
            name,
            own_gil: false,
            #[cfg(Py_3_15)]
            slots,
            // -1 is never expected to be a valid interpreter ID
            #[cfg(all(
                not(any(PyPy, GraalPy)),
                not(all(windows, Py_LIMITED_API, not(Py_3_10)))
            ))]
            interpreter: AtomicI64::new(-1),
            module: PyOnceLock::new(),
        }
    }

    /// Constructs a multi-phase module whose state is owned by each Python module instance.
    ///
    /// # Safety
    ///
    /// The extension must audit its initializer, callbacks, and dependencies for
    /// simultaneous use in interpreters with independent GILs. Python references
    /// must be used and released while attached to their owner. Process-wide Python
    /// caches (including generated pyclass types) and implicit attachments to the
    /// main interpreter are incompatible with this contract.
    pub const unsafe fn new_own_gil(
        name: &'static CStr,
        doc: &'static CStr,
        slots: &'static PrimaryModuleSlots,
        secondary_slots: &'static SecondaryModuleSlots,
    ) -> Self {
        cfg_select! {
            all(Py_3_12, not(any(Py_3_15, Py_LIMITED_API, Py_GIL_DISABLED, PyPy, GraalPy, RustPython))) => {
                use super::pymodule_state::{State, clear, free, traverse};
                let mut def = Self::new(name, doc, slots, secondary_slots);
                def.own_gil = true;
                let raw = def.ffi_def.get_mut();
                raw.m_size = core::mem::size_of::<State>() as ffi::Py_ssize_t;
                raw.m_traverse = Some(traverse);
                raw.m_clear = Some(clear);
                raw.m_free = Some(free);
                def
            }
            _ => {
                let _ = (name, doc, slots, secondary_slots);
                panic!("unsafe(own_gil) requires GIL-enabled CPython 3.12 through 3.14 with the full C API")
            }
        }
    }

    #[cfg(all(
        Py_3_12,
        not(any(Py_3_15, Py_LIMITED_API, Py_GIL_DISABLED, PyPy, GraalPy, RustPython))
    ))]
    pub(super) fn owns_state(&self, module: &Bound<'_, PyModule>) -> bool {
        // SAFETY: module is alive and attached. A matching PyModuleDef selects our layout.
        self.own_gil && unsafe { ffi::PyModule_GetDef(module.as_ptr()) == self.ffi_def.get() }
    }

    #[cfg(not(all(Py_LIMITED_API, Py_GIL_DISABLED)))]
    pub fn init_multi_phase(&'static self) -> *mut ffi::PyObject {
        unsafe { ffi::PyModuleDef_Init(self.ffi_def.get()) }
    }

    // Called with a current thread state. Use the C API here: a rejected import must
    // not enter a PyO3 callback, which could drain pending Python references.
    unsafe fn check_interpreter(&self) -> c_int {
        #[cfg(all(
            not(any(PyPy, GraalPy)),
            not(all(windows, Py_LIMITED_API, not(Py_3_10)))
        ))]
        {
            let current = unsafe { ffi::PyInterpreterState_GetID(ffi::PyInterpreterState_Get()) };
            if current < 0 {
                return -1;
            }
            match self
                .interpreter
                .compare_exchange(-1, current, Ordering::SeqCst, Ordering::SeqCst)
            {
                Err(owner) if owner != current => {
                    unsafe {
                        ffi::PyErr_SetString(
                            ffi::PyExc_ImportError,
                            c"this PyO3 module is already owned by another interpreter and has not opted in to subinterpreter support".as_ptr(),
                        );
                    }
                    return -1;
                }
                _ => {}
            }
        }
        0
    }

    /// Runs the exec slot of a macro-generated module.
    ///
    /// # Safety
    /// The calling thread must be attached to the interpreter that owns `module`,
    /// and `module` must be a live module for this definition.
    pub unsafe fn exec(
        &self,
        module: *mut ffi::PyObject,
        f: for<'a, 'py> fn(&'a Bound<'py, PyModule>) -> PyResult<()>,
    ) -> c_int {
        // Embedders can disable CPython's module compatibility check. Older
        // Python versions also import extensions without looking at that slot.
        if !self.own_gil && unsafe { self.check_interpreter() } < 0 {
            return -1;
        }
        unsafe { crate::impl_::trampoline::module_exec(module, f) }
    }

    /// Builds a module object directly. Used for [`#[pymodule]`][crate::pymodule] submodules.
    pub fn make_module(&'static self, py: Python<'_>) -> PyResult<Py<PyModule>> {
        #[cfg(all(
            Py_3_12,
            not(any(Py_3_15, Py_LIMITED_API, Py_GIL_DISABLED, PyPy, GraalPy, RustPython))
        ))]
        if self.own_gil {
            // Let importlib own the cache, locking, and retry behavior in this interpreter.
            // A custom loader or sys.modules entry can return an unrelated object.
            let imported =
                unsafe { ffi::PyImport_ImportModule(self.name.as_ptr()).assume_owned_or_err(py) }?;
            if let Ok(module) = imported.cast_into::<PyModule>() {
                if self.owns_state(&module) {
                    return Ok(module.unbind());
                }
            }
            return Err(crate::exceptions::PyImportError::new_err(
                "import returned a different module than the requested own-GIL extension",
            ));
        }
        // Check before accessing the cached module, even when its exec slot is skipped.
        err::error_on_negative(py, unsafe { self.check_interpreter() })?;
        cfg_select! {
            all(windows, Py_LIMITED_API, not(Py_3_10), not(any(PyPy, GraalPy))) => {
                // Python 3.9's python3.dll lacks PyInterpreterState_Get.
                if self.module.get(py).is_some() {
                    return Err(PyImportError::new_err(
                        "PyO3 modules compiled for the stable API on Windows targeting Python 3.9 may only be initialized once per interpreter process",
                    ));
                }
            }
            _ => {
                if let Some(cached) = self.module.get(py) {
                    return Ok(cached.clone_ref(py));
                }
            }
        }

        // Resolve the spec factory in the interpreter constructing the module.
        let simple_ns = py.import("types")?.getattr("SimpleNamespace")?;

        let kwargs = PyDict::new(py);
        kwargs.set_item("name", self.name)?;
        let spec = simple_ns.call((), Some(&kwargs))?;

        self.module
            .get_or_try_init(py, || {
                // SAFETY: slots / def are static and fully initialized, spec is a valid object,
                // and these functions are known to create a valid module object on success
                let module: Bound<'_, PyModule> = unsafe {
                    cfg_select! {
                        Py_3_15 => ffi::PyModule_FromSlotsAndSpec(self.get_slots(), spec.as_ptr()),
                        not(Py_3_15) => ffi::PyModule_FromDefAndSpec(self.ffi_def.get(), spec.as_ptr()),
                    }.assume_owned_or_err(py)
                    .cast_into_unchecked()
                }?;

                // SAFETY: module is a known valid module object
                err::error_on_negative(py, unsafe {
                    cfg_select! {
                        Py_3_15 => ffi::PyModule_Exec(module.as_ptr()),
                        not(Py_3_15) => ffi::PyModule_ExecDef(module.as_ptr(), self.ffi_def.get()),
                    }
                })?;

                Ok(module.unbind())
            })
            .map(|py_module| py_module.clone_ref(py))
    }

    #[cfg(Py_3_15)]
    pub fn get_slots(&'static self) -> *mut ffi::PySlot {
        array_ptr_as_mut(self.slots.0.get())
    }
}

/// Defines the `PyModExport_<name>` entry point used by Python 3.15 and newer.
///
/// This is wrapped in a `macro_rules!` so the proc-macro backend can emit a single
/// version-agnostic invocation; the body only expands on Python 3.15+, where
/// `ffi::PySlot` is defined.
#[cfg(Py_3_15)]
#[doc(hidden)]
#[macro_export]
macro_rules! __pyo3_pymodexport {
    ($symbol:literal, $def:path) => {
        #[doc(hidden)]
        #[unsafe(export_name = $symbol)]
        pub unsafe extern "C" fn __pyo3_export() -> *mut $crate::ffi::PySlot {
            $def.get_slots()
        }
    };
}

#[cfg(not(Py_3_15))]
#[doc(hidden)]
#[macro_export]
macro_rules! __pyo3_pymodexport {
    ($symbol:literal, $def:path) => {};
}

/// Defines the `PyInit_<name>` entry point used by Python 3.14 and older.
///
/// This is wrapped in a `macro_rules!` so the proc-macro backend can emit a single
/// version-agnostic invocation; the body only expands on Python 3.14 and older
#[cfg(not(all(Py_3_15, Py_LIMITED_API, Py_GIL_DISABLED)))]
#[doc(hidden)]
#[macro_export]
macro_rules! __pyo3_pyinit {
    ($symbol:literal, $def:path) => {
        #[doc(hidden)]
        #[unsafe(export_name = $symbol)]
        pub unsafe extern "C" fn __pyo3_init() -> *mut $crate::ffi::PyObject {
            $def.init_multi_phase()
        }
    };
}

#[cfg(all(Py_3_15, Py_LIMITED_API, Py_GIL_DISABLED))]
#[doc(hidden)]
#[macro_export]
macro_rules! __pyo3_pyinit {
    ($symbol:literal, $def:path) => {};
}

/// Type of the exec slot used to initialise module contents
pub type ModuleExecSlot = unsafe extern "C" fn(*mut ffi::PyObject) -> c_int;

const MAX_SLOTS: usize =
    // Py_mod_exec
    1 +
    // Py_mod_multiple_interpreters
    cfg!(all(Py_3_12, not(any(PyPy, GraalPy)))) as usize +
    // Py_mod_gil
    cfg!(Py_3_13) as usize +
    // Py_mod_name, Py_mod_doc, and Py_mod_abi
    3 * (cfg!(Py_3_15) as usize);
const MAX_SLOTS_WITH_TRAILING_NULL: usize = MAX_SLOTS + 1;

/// On Python 3.15+ we use `PySlot` system and `PyModule_FromSlotsAndSpec`
#[cfg(Py_3_15)]
pub type PrimaryModuleSlots = PyModuleSlots;
#[cfg(all(Py_3_15, not(all(Py_LIMITED_API, Py_GIL_DISABLED))))]
pub type SecondaryModuleSlots = PyModuleDefSlots;

/// On Python 3.14 and older the primary system is `ffi::PyModuleDef`.
#[cfg(not(Py_3_15))]
pub type PrimaryModuleSlots = PyModuleDefSlots;
#[cfg(not(all(Py_3_15, not(all(Py_LIMITED_API, Py_GIL_DISABLED)))))]
pub type SecondaryModuleSlots = ();

pub const fn secondary_slots(slots: &'static PrimaryModuleSlots) -> SecondaryModuleSlots {
    cfg_select! {
        // On Python 3.15+ we populate `PyModuleDefSlots` to point at primary slots
        // (as long as not using abi3t where `PyModuleDef` is opaque and we cannot know the layout)
        all(Py_3_15, not(all(Py_LIMITED_API, Py_GIL_DISABLED))) => PyModuleDefSlots(UnsafeCell::new([
            ffi::PyModuleDef_Slot {
                slot: ffi::Py_slot_subslots,
                value: slots.0.get().cast(),
            },
            // SAFETY: terminator of C-style array
            unsafe { core::mem::zeroed() },
        ])),
        // Older versions have no secondary slots
        _ => { let _ = slots; }
    }
}

/// Builder to create module slots. The size of the number of slots desired must
/// be known up front, and N needs to be at least one greater than the number of
/// actual slots pushed due to the need to have a zeroed element on the end.
pub struct PyModuleSlotsBuilder {
    // values (initially all zeroed)
    slots: PrimaryModuleSlots,
    // current length
    len: usize,
}

// note that macros cannot use conditional compilation,
// so all implementations below must be available in all
// Python versions
// By handling it here we can avoid conditional
// compilation within the macros; they can always emit
// e.g. a `.with_gil_used()` call.
impl PyModuleSlotsBuilder {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        Self {
            slots: cfg_select! {
                Py_3_15 => PyModuleSlots(UnsafeCell::new(
                    // SAFETY: `PySlot` is legal to be zeroed (terminates C-style array)
                    [unsafe { core::mem::zeroed::<ffi::PySlot>() }; MAX_SLOTS_WITH_TRAILING_NULL],
                )),
                _ => PyModuleDefSlots(UnsafeCell::new(
                    // SAFETY: `PyModuleDef_Slot` is legal to be zeroed (terminates C-style array)
                    [unsafe { core::mem::zeroed::<ffi::PyModuleDef_Slot>() }; MAX_SLOTS_WITH_TRAILING_NULL],
                ))
            },
            len: 0,
        }
    }

    pub const fn with_mod_exec(self, exec: ModuleExecSlot) -> Self {
        #[cfg(not(Py_3_15))]
        {
            self.push(ffi::Py_mod_exec, exec as *mut c_void)
        }
        #[cfg(Py_3_15)]
        {
            // safety: exce is not NULL
            self.push_value(unsafe { ffi::PySlot_FUNC(ffi::Py_mod_exec, exec as *mut c_void) })
        }
    }

    pub const fn with_gil_used(self, gil_used: bool) -> Self {
        #[cfg(all(Py_3_13, not(Py_3_15)))]
        {
            self.push(
                ffi::Py_mod_gil,
                if gil_used {
                    ffi::Py_MOD_GIL_USED
                } else {
                    ffi::Py_MOD_GIL_NOT_USED
                },
            )
        }

        #[cfg(Py_3_15)]
        {
            self.push_value(ffi::PySlot_DATA(
                ffi::Py_mod_gil,
                if gil_used {
                    ffi::Py_MOD_GIL_USED
                } else {
                    ffi::Py_MOD_GIL_NOT_USED
                },
            ))
        }

        #[cfg(not(Py_3_13))]
        {
            // Silence unused variable warning
            let _ = gil_used;
            self
        }
    }

    pub const fn with_subinterpreters_disabled(self) -> Self {
        // Without this slot CPython assumes a multi-phase extension supports
        // subinterpreters that share the main interpreter's GIL.
        cfg_select! {
            all(Py_3_15, not(any(PyPy, GraalPy))) => self.push_value(ffi::PySlot_DATA(
                ffi::Py_mod_multiple_interpreters,
                ffi::Py_MOD_MULTIPLE_INTERPRETERS_NOT_SUPPORTED,
            )),
            all(Py_3_12, not(any(PyPy, GraalPy))) => self.push(
                ffi::Py_mod_multiple_interpreters,
                ffi::Py_MOD_MULTIPLE_INTERPRETERS_NOT_SUPPORTED,
            ),
            _ => self,
        }
    }

    pub const fn with_own_gil(self) -> Self {
        cfg_select! {
            all(Py_3_12, not(any(Py_3_15, Py_LIMITED_API, Py_GIL_DISABLED, PyPy, GraalPy, RustPython))) =>
                self.push(ffi::Py_mod_multiple_interpreters, ffi::Py_MOD_PER_INTERPRETER_GIL_SUPPORTED),
            // new_own_gil rejects unsupported targets during const evaluation.
            _ => self,
        }
    }

    pub const fn with_name(self, name: &'static CStr) -> Self {
        #[cfg(Py_3_15)]
        {
            self.push_value(ffi::PySlot_STATIC_DATA(
                ffi::Py_mod_name,
                name.as_ptr() as *mut c_void,
            ))
        }

        #[cfg(not(Py_3_15))]
        {
            // Silence unused variable warning
            let _ = name;
            self
        }
    }

    pub const fn with_abi_info(self) -> Self {
        #[cfg(Py_3_15)]
        {
            ffi::PyABIInfo_VAR!(ABI_INFO);
            self.push_value(ffi::PySlot_STATIC_DATA(
                ffi::Py_mod_abi,
                (&raw mut ABI_INFO).cast(),
            ))
        }

        #[cfg(not(Py_3_15))]
        {
            self
        }
    }

    pub const fn with_doc(self, doc: &'static CStr) -> Self {
        #[cfg(Py_3_15)]
        {
            self.push_value(ffi::PySlot_STATIC_DATA(
                ffi::Py_mod_doc,
                doc.as_ptr() as *mut c_void,
            ))
        }

        #[cfg(not(Py_3_15))]
        {
            // Silence unused variable warning
            let _ = doc;
            self
        }
    }

    pub const fn build(self) -> PrimaryModuleSlots {
        self.slots
    }

    #[cfg(not(Py_3_15))]
    const fn push(mut self, slot: c_int, value: *mut c_void) -> Self {
        // Required to guarantee there's still a zeroed element
        // at the end
        assert!(
            self.len < MAX_SLOTS,
            "Cannot add more than MAX_SLOTS slots to a PyModuleSlots",
        );
        self.slots.0.get_mut()[self.len] = ffi::PyModuleDef_Slot { slot, value };
        self.len += 1;
        self
    }

    #[cfg(Py_3_15)]
    const fn push_value(mut self, value: ffi::PySlot) -> Self {
        assert!(
            self.len < MAX_SLOTS,
            "Cannot add more than MAX_SLOTS slots to a PyModuleSlots",
        );
        self.slots.0.get_mut()[self.len] = value;
        self.len += 1;
        self
    }
}

/// Wrapper to safely store module slots, to be used in a `ModuleDef`.
pub struct PyModuleSlots(
    // necessarily empty before Python 3.15; PySlot doesn't exist
    #[cfg(Py_3_15)] UnsafeCell<[ffi::PySlot; MAX_SLOTS_WITH_TRAILING_NULL]>,
);

/// Slots to populate a `PyModuleDef`
/// Cannot create a `PyModuleDef` on abi3t due to lack of knowledge of object layout
#[cfg(not(all(Py_LIMITED_API, Py_GIL_DISABLED)))]
pub struct PyModuleDefSlots(
    UnsafeCell<
        [ffi::PyModuleDef_Slot; cfg_select! {
            // on Python 3.15+ only one slot for pointing at the primary slots, plus trailing null
            Py_3_15 => 2,
            _ => MAX_SLOTS_WITH_TRAILING_NULL
        }],
    >,
);

// It might be possible to avoid this with SyncUnsafeCell in the future
//
// SAFETY: the inner values are only accessed within a `ModuleDef`,
// used to call `PyModule_FromSlotsAndSpec`
unsafe impl Sync for PyModuleSlots {}
// SAFETY: the inner values are only accessed within a `ModuleDef`,
// which only uses them to build the `ffi::ModuleDef`.
#[cfg(not(all(Py_LIMITED_API, Py_GIL_DISABLED)))]
unsafe impl Sync for PyModuleDefSlots {}

/// Used to accept either `()` or `Result<(), E>` from a `#[pymodule_init]` function.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a suitable return value for `#[pymodule_init]` functions",
    note = "`#[pymodule_init]` functions may return `()` or `Result<(), E>` where `PyErr: From<E>`"
)]
pub trait PyModuleInitResult {
    fn into_result(self) -> PyResult<()>;
}

impl PyModuleInitResult for () {
    fn into_result(self) -> PyResult<()> {
        Ok(())
    }
}

impl<E> PyModuleInitResult for Result<(), E>
where
    PyErr: From<E>,
{
    fn into_result(self) -> PyResult<()> {
        self.map_err(PyErr::from)
    }
}

/// Trait to add an element (class, function...) to a module.
///
/// Currently only implemented for classes.
pub trait PyAddToModule: crate::sealed::Sealed {
    fn add_to_module(&'static self, module: &Bound<'_, PyModule>) -> PyResult<()>;
}

/// For adding native types (non-pyclass) to a module.
pub struct AddTypeToModule<T>(PhantomData<T>);

impl<T> AddTypeToModule<T> {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        AddTypeToModule(PhantomData)
    }
}

impl<T: PyTypeInfo> PyAddToModule for AddTypeToModule<T> {
    fn add_to_module(&'static self, module: &Bound<'_, PyModule>) -> PyResult<()> {
        let object = T::type_object(module.py());
        module.add(object.name()?, object)
    }
}

/// For adding a class to a module.
pub struct AddClassToModule<T>(PhantomData<T>);

impl<T> AddClassToModule<T> {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        AddClassToModule(PhantomData)
    }
}

impl<T: PyClass> PyAddToModule for AddClassToModule<T> {
    fn add_to_module(&'static self, module: &Bound<'_, PyModule>) -> PyResult<()> {
        module.add_class::<T>()
    }
}

/// For exporting a protocol declared with `pyprotocol!`: it only exists in the stubs.
#[cfg(feature = "experimental-inspect")]
pub struct AddProtocolToModule;

#[cfg(feature = "experimental-inspect")]
impl PyAddToModule for AddProtocolToModule {
    fn add_to_module(&'static self, _module: &Bound<'_, PyModule>) -> PyResult<()> {
        Ok(())
    }
}

/// For adding a function to a module.
impl PyAddToModule for PyFunctionDef {
    fn add_to_module(&'static self, module: &Bound<'_, PyModule>) -> PyResult<()> {
        // safety: self is static
        module.add_function(self.create_py_c_function(module.py(), Some(module))?)
    }
}

/// For adding a module to a module.
impl PyAddToModule for ModuleDef {
    fn add_to_module(&'static self, module: &Bound<'_, PyModule>) -> PyResult<()> {
        module.add_submodule(self.make_module(module.py())?.bind(module.py()))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use alloc::borrow::Cow;
    use core::{ffi::CStr, ffi::c_int};

    use crate::impl_::trampoline;

    use super::*;

    unsafe extern "C" fn module_exec(_module: *mut ffi::PyObject) -> c_int {
        0
    }

    #[test]
    fn module_init() {
        unsafe extern "C" fn module_exec(module: *mut ffi::PyObject) -> c_int {
            unsafe {
                trampoline::module_exec(module, |m| {
                    m.add("SOME_CONSTANT", 42)?;
                    Ok(())
                })
            }
        }

        static NAME: &CStr = c"test_module";
        static DOC: &CStr = c"some doc";

        static SLOTS: PrimaryModuleSlots = PyModuleSlotsBuilder::new()
            .with_mod_exec(module_exec)
            .with_gil_used(false)
            .with_abi_info()
            .with_name(NAME)
            .with_doc(DOC)
            .build();

        static SECONDARY_SLOTS: SecondaryModuleSlots = secondary_slots(&SLOTS);

        static MODULE_DEF: ModuleDef = ModuleDef::new(NAME, DOC, &SLOTS, &SECONDARY_SLOTS);

        Python::attach(|py| {
            let module = MODULE_DEF.make_module(py).unwrap().into_bound(py);
            assert_eq!(
                module
                    .getattr("__name__")
                    .unwrap()
                    .extract::<Cow<'_, str>>()
                    .unwrap(),
                "test_module",
            );
            assert_eq!(
                module
                    .getattr("__doc__")
                    .unwrap()
                    .extract::<Cow<'_, str>>()
                    .unwrap(),
                "some doc",
            );
            assert_eq!(
                module
                    .getattr("SOME_CONSTANT")
                    .unwrap()
                    .extract::<u8>()
                    .unwrap(),
                42,
            );
        })
    }

    #[test]
    fn module_def_new() {
        // To get coverage for ModuleDef::new() need to create a non-static ModuleDef, however init
        // etc require static ModuleDef, so this test needs to be separated out.
        static NAME: &CStr = c"test_module";
        static DOC: &CStr = c"some doc";

        static SLOTS: PrimaryModuleSlots = PyModuleSlotsBuilder::new().build();
        static SECONDARY_SLOTS: SecondaryModuleSlots = secondary_slots(&SLOTS);

        let module_def: ModuleDef = ModuleDef::new(NAME, DOC, &SLOTS, &SECONDARY_SLOTS);

        #[cfg(not(all(Py_LIMITED_API, Py_GIL_DISABLED)))]
        unsafe {
            let expected_slots = cfg_select! {
                Py_3_15 => SECONDARY_SLOTS.0.get().cast(),
                _ => SLOTS.0.get().cast(),
            };
            assert_eq!((*module_def.ffi_def.get()).m_slots, expected_slots);
        }
        #[cfg(all(Py_3_15, not(all(Py_LIMITED_API, Py_GIL_DISABLED))))]
        unsafe {
            let secondary_slots = &*SECONDARY_SLOTS.0.get();
            assert_eq!(secondary_slots[0].slot, ffi::Py_slot_subslots);
            assert_eq!(secondary_slots[0].value, SLOTS.0.get().cast());
            assert!(secondary_slots[1] == ffi::PyModuleDef_Slot::default());
        }

        assert_eq!(module_def.name, NAME);
    }

    #[test]
    #[cfg(panic = "unwind")]
    fn test_build_maximal_slots() {
        let mut builder = PyModuleSlotsBuilder::new()
            .with_mod_exec(module_exec)
            .with_subinterpreters_disabled()
            .with_name(c"test_module")
            .with_doc(c"some doc")
            .with_gil_used(false)
            .with_abi_info();

        #[cfg(Py_3_15)]
        {
            let second_last = builder.slots.0.get_mut()[builder.len - 1];
            let last = builder.slots.0.get_mut()[builder.len];
            let zeroed = unsafe { core::mem::zeroed() };
            fn raw_bytes(inst: &ffi::PySlot) -> &[u8] {
                unsafe {
                    core::slice::from_raw_parts(
                        inst as *const ffi::PySlot as *const u8,
                        core::mem::size_of::<ffi::PySlot>(),
                    )
                }
            }
            let zeroed_bytes = raw_bytes(&zeroed);
            assert_eq!(raw_bytes(&last), zeroed_bytes);
            assert_ne!(raw_bytes(&second_last), zeroed_bytes);
        }
        #[cfg(not(Py_3_15))]
        {
            let second_last = builder.slots.0.get_mut()[builder.len - 1];
            let last = builder.slots.0.get_mut()[builder.len];
            let zeroed = ffi::PyModuleDef_Slot::default();
            assert!(last == zeroed);
            assert!(second_last != zeroed);
        }
        assert!(builder.len == MAX_SLOTS);

        let result = std::panic::catch_unwind(|| builder.with_mod_exec(module_exec).build());

        assert!(result.is_err());
    }

    #[test]
    #[should_panic]
    fn test_module_slots_builder_overflow() {
        let mut builder = PyModuleSlotsBuilder::new();
        for _ in 0..MAX_SLOTS + 1 {
            builder = builder.with_mod_exec(module_exec);
        }
    }
}
