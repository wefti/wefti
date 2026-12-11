#----------------------------------------------------------------
# Generated CMake target import file for configuration "Debug".
#----------------------------------------------------------------

# Commands may need to know the format version.
set(CMAKE_IMPORT_FILE_VERSION 1)

# Import target "ns::st" for configuration "Debug"
set_property(TARGET ns::st APPEND PROPERTY IMPORTED_CONFIGURATIONS DEBUG)
set_target_properties(ns::st PROPERTIES
  IMPORTED_LINK_INTERFACE_LANGUAGES_DEBUG "C"
  IMPORTED_LOCATION_DEBUG "${_IMPORT_PREFIX}/lib/libst.a"
  )

list(APPEND _cmake_import_check_targets ns::st )
list(APPEND _cmake_import_check_files_for_ns::st "${_IMPORT_PREFIX}/lib/libst.a" )

# Import target "ns::sh" for configuration "Debug"
set_property(TARGET ns::sh APPEND PROPERTY IMPORTED_CONFIGURATIONS DEBUG)
set_target_properties(ns::sh PROPERTIES
  IMPORTED_LOCATION_DEBUG "${_IMPORT_PREFIX}/lib/libsh.dylib"
  IMPORTED_SONAME_DEBUG "@rpath/libsh.dylib"
  )

list(APPEND _cmake_import_check_targets ns::sh )
list(APPEND _cmake_import_check_files_for_ns::sh "${_IMPORT_PREFIX}/lib/libsh.dylib" )

# Commands beyond this point should not need to know the version.
set(CMAKE_IMPORT_FILE_VERSION)
