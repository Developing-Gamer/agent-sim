# Builds only Darling's server (darlingserver) from x86Sim's Darling, without the rest of Darling: the server, its MIG
# (bootstrap_cmds) and libsimple. Darling's own build configures all of its about 160 submodules (6 GB) first, though
# the server uses three of them. scripts/patch-x86sim.sh fetches those and configures this project.
#
#   cmake -S patches/x86sim/darlingserver -B <build> -DDARLING_SRC=<Darling's source tree>
#
# The flags and definitions are the ones Darling's CMakeLists.txt and src/CMakeLists.txt give the server. Like them,
# this file is under GPL-3.0-or-later.
cmake_minimum_required(VERSION 3.18)

set(CMAKE_SKIP_RPATH TRUE)

project(darlingserver-only C CXX)

# what MIG generates its stubs for
if (CMAKE_SYSTEM_PROCESSOR MATCHES "aarch64|arm64")
	set(APPLE_ARCH_PRIMARY arm64)
	set(APPLE_TARGET_TRIPLET_PRIMARY aarch64-apple-darwin20)
else()
	set(APPLE_ARCH_PRIMARY x86_64)
	set(APPLE_TARGET_TRIPLET_PRIMARY x86_64-apple-darwin20)
endif()

if (NOT EXISTS "${DARLING_SRC}/src/external/darlingserver/CMakeLists.txt")
	message(FATAL_ERROR "DARLING_SRC must name Darling's source tree, with src/external/darlingserver")
endif()
if (NOT CMAKE_BUILD_TYPE)
	set(CMAKE_BUILD_TYPE RelWithDebInfo CACHE STRING "" FORCE)
endif()

# Darling builds with assertions: the server's own checks stay in
foreach (lang C CXX)
	foreach (config RELEASE RELWITHDEBINFO MINSIZEREL)
		string(REPLACE "-DNDEBUG" "" CMAKE_${lang}_FLAGS_${config} "${CMAKE_${lang}_FLAGS_${config}}")
	endforeach()
endforeach()

# C that predates C99, which newer clang turned from warnings into errors
set(warnings -Wno-nullability-completeness -Wno-deprecated-declarations -Wno-availability -Wno-expansion-to-defined
	-Wno-elaborated-enum-base -Wno-undef-prefix)
if (CMAKE_C_COMPILER_VERSION VERSION_GREATER_EQUAL 16)
	list(APPEND warnings -Wno-error=implicit-function-declaration -Wno-error=implicit-int -Wno-error=int-conversion
		-Wno-error=incompatible-function-pointer-types)
endif()
if (CMAKE_C_COMPILER_VERSION VERSION_GREATER_EQUAL 22)
	list(APPEND warnings -Wno-error=incompatible-pointer-types)
endif()
list(JOIN warnings " " warnings)
string(APPEND CMAKE_C_FLAGS " ${warnings}")
string(APPEND CMAKE_CXX_FLAGS " ${warnings}")

add_definitions(-DDARLING)
set(DARLING TRUE)

list(APPEND CMAKE_MODULE_PATH "${DARLING_SRC}/cmake")
include(mig)

# darling-config.h carries the install paths the server uses
configure_file("${DARLING_SRC}/src/include/darling-config.h.in" src/include/darling-config.h)
include_directories("${CMAKE_CURRENT_BINARY_DIR}/src/include" "${DARLING_SRC}/src/include")

# the real-time signal numbers, for code that cannot include Linux's headers
add_executable(rtsig "${DARLING_SRC}/src/startup/rtsig.c")
set_target_properties(rtsig PROPERTIES RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/src/startup")
add_custom_command(OUTPUT "${CMAKE_BINARY_DIR}/src/startup/rtsig.h" DEPENDS rtsig
	COMMAND rtsig "${CMAKE_BINARY_DIR}/src/startup/rtsig.h")
add_custom_target(rtsig_h DEPENDS "${CMAKE_BINARY_DIR}/src/startup/rtsig.h")

add_subdirectory("${DARLING_SRC}/src/libsimple" src/libsimple)
add_subdirectory("${DARLING_SRC}/src/external/darlingserver" src/external/darlingserver)
include_directories("${DARLING_SRC}/basic-headers")
add_subdirectory("${DARLING_SRC}/src/external/bootstrap_cmds" src/external/bootstrap_cmds)
