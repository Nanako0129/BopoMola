# The fcitx5 addon of 善解 (LINUX-C5 §2.2; docs/spec/linux.md §7). Not part of the cargo workspace: build the Rust client
# first (cargo build --release -p bopomola-fcitx5-client, with BOPOMOLA_ENGINE_PATH set to the installed engine), then this.
# One source for fcitx5 5.0.14 to 5.1.x. `bopomola_obj` alone is what the old-distribution CI jobs compile (headers and API
# only); `bopomola` links it with the Rust static library into libbopomola.so.
cmake_minimum_required(VERSION 3.16)
project(bopomola-fcitx5 VERSION 0.0.0 LANGUAGES CXX)

find_package(Fcitx5Core REQUIRED)
find_package(Threads REQUIRED)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_VISIBILITY_PRESET hidden)
set(CMAKE_VISIBILITY_INLINES_HIDDEN ON)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

set(BOPOMOLA_CLIENT_LIB "${CMAKE_CURRENT_SOURCE_DIR}/../../target/release/libbopomola_fcitx5_client.a"
    CACHE FILEPATH "The Rust static library bopomola-fcitx5-client")

add_library(bopomola_obj OBJECT src/bopomola.cpp)
target_include_directories(bopomola_obj PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/../fcitx5-client/include")
target_link_libraries(bopomola_obj PRIVATE Fcitx5::Core)
target_compile_options(bopomola_obj PRIVATE -Wall -Wextra)

add_library(bopomola MODULE $<TARGET_OBJECTS:bopomola_obj>)
set_target_properties(bopomola PROPERTIES PREFIX "lib" OUTPUT_NAME "bopomola")
# The Rust static library's symbols stay inside the .so (LINUX-C5 §2.2 item 1); only fcitx's factory entry is exported
# (exports.map).
target_link_libraries(bopomola PRIVATE Fcitx5::Core "${BOPOMOLA_CLIENT_LIB}" Threads::Threads ${CMAKE_DL_LIBS} m)
target_link_options(bopomola PRIVATE "-Wl,--exclude-libs,ALL" "-Wl,--no-undefined" "-Wl,--gc-sections"
                    "-Wl,--version-script=${CMAKE_CURRENT_SOURCE_DIR}/exports.map")
set_property(TARGET bopomola APPEND PROPERTY LINK_DEPENDS "${CMAKE_CURRENT_SOURCE_DIR}/exports.map")

if(NOT DEFINED FCITX_INSTALL_ADDONDIR)
  set(FCITX_INSTALL_ADDONDIR "${CMAKE_INSTALL_PREFIX}/lib/fcitx5")
endif()
if(NOT DEFINED FCITX_INSTALL_PKGDATADIR)
  set(FCITX_INSTALL_PKGDATADIR "${CMAKE_INSTALL_PREFIX}/share/fcitx5")
endif()
install(TARGETS bopomola DESTINATION "${FCITX_INSTALL_ADDONDIR}")
install(FILES data/bopomola-addon.conf DESTINATION "${FCITX_INSTALL_PKGDATADIR}/addon" RENAME bopomola.conf)
install(FILES data/bopomola-im.conf DESTINATION "${FCITX_INSTALL_PKGDATADIR}/inputmethod" RENAME bopomola.conf)
