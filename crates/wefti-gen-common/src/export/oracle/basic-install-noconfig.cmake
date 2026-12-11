#----------------------------------------------------------------
# Generated CMake target import file.
#----------------------------------------------------------------

# Commands may need to know the format version.
set(CMAKE_IMPORT_FILE_VERSION 1)

# Import target "ns::st" for configuration ""
set_property(TARGET ns::st APPEND PROPERTY IMPORTED_CONFIGURATIONS NOCONFIG)
set_target_properties(ns::st PROPERTIES
  IMPORTED_LINK_INTERFACE_LANGUAGES_NOCONFIG "C"
  IMPORTED_LOCATION_NOCONFIG "${_IMPORT_PREFIX}/lib/libst.a"
  )

list(APPEND _cmake_import_check_targets ns::st )
list(APPEND _cmake_import_check_files_for_ns::st "${_IMPORT_PREFIX}/lib/libst.a" )

# Import target "ns::sh" for configuration ""
set_property(TARGET ns::sh APPEND PROPERTY IMPORTED_CONFIGURATIONS NOCONFIG)
set_target_properties(ns::sh PROPERTIES
  IMPORTED_LOCATION_NOCONFIG "${_IMPORT_PREFIX}/lib/libsh.1.2.3.dylib"
  IMPORTED_SONAME_NOCONFIG "@rpath/libsh.1.dylib"
  )

list(APPEND _cmake_import_check_targets ns::sh )
list(APPEND _cmake_import_check_files_for_ns::sh "${_IMPORT_PREFIX}/lib/libsh.1.2.3.dylib" )

# Import target "ns::exe" for configuration ""
set_property(TARGET ns::exe APPEND PROPERTY IMPORTED_CONFIGURATIONS NOCONFIG)
set_target_properties(ns::exe PROPERTIES
  IMPORTED_LOCATION_NOCONFIG "${_IMPORT_PREFIX}/bin/exe"
  )

list(APPEND _cmake_import_check_targets ns::exe )
list(APPEND _cmake_import_check_files_for_ns::exe "${_IMPORT_PREFIX}/bin/exe" )

# Commands beyond this point should not need to know the version.
set(CMAKE_IMPORT_FILE_VERSION)
