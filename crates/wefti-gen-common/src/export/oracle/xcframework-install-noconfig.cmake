#----------------------------------------------------------------
# Generated CMake target import file.
#----------------------------------------------------------------

# Commands may need to know the format version.
set(CMAKE_IMPORT_FILE_VERSION 1)

# Import target "t" for configuration ""
set_property(TARGET t APPEND PROPERTY IMPORTED_CONFIGURATIONS NOCONFIG)
set_target_properties(t PROPERTIES
  IMPORTED_LINK_INTERFACE_LANGUAGES_NOCONFIG "C"
  )
if(NOT CMAKE_VERSION VERSION_LESS "3.28" AND IS_DIRECTORY "${_IMPORT_PREFIX}/lib/t.xcframework")
  set_property(TARGET t PROPERTY IMPORTED_LOCATION_NOCONFIG "${_IMPORT_PREFIX}/lib/t.xcframework")
else()
  set_property(TARGET t PROPERTY IMPORTED_LOCATION_NOCONFIG "${_IMPORT_PREFIX}/lib/libt.a")
endif()

list(APPEND _cmake_import_check_targets t )
set(_cmake_import_check_xcframework_for_t "${_IMPORT_PREFIX}/lib/t.xcframework")
list(APPEND _cmake_import_check_files_for_t "${_IMPORT_PREFIX}/lib/libt.a" )

# Import target "u" for configuration ""
set_property(TARGET u APPEND PROPERTY IMPORTED_CONFIGURATIONS NOCONFIG)
set_target_properties(u PROPERTIES
  IMPORTED_SONAME_NOCONFIG "@rpath/libu.dylib"
  )
if(NOT CMAKE_VERSION VERSION_LESS "3.28" AND IS_DIRECTORY "/abs/u.xcframework")
  set_property(TARGET u PROPERTY IMPORTED_LOCATION_NOCONFIG "/abs/u.xcframework")
else()
  set_property(TARGET u PROPERTY IMPORTED_LOCATION_NOCONFIG "${_IMPORT_PREFIX}/lib/libu.dylib")
endif()

list(APPEND _cmake_import_check_targets u )
set(_cmake_import_check_xcframework_for_u "/abs/u.xcframework")
list(APPEND _cmake_import_check_files_for_u "${_IMPORT_PREFIX}/lib/libu.dylib" )

# Commands beyond this point should not need to know the version.
set(CMAKE_IMPORT_FILE_VERSION)
