cmake_minimum_required(VERSION 3.22)
project(miru-enroll LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_AUTOMOC ON)

find_package(Qt6 REQUIRED COMPONENTS Core Gui Quick QuickControls2)

qt_standard_project_setup(REQUIRES 6.4)

qt_add_executable(miru-enroll
    src/main.cpp
    src/CircularVideoItem.h
    src/EnrollBridge.h
    src/EnrollBridge.cpp
    src/Theme.h
)

qt_add_qml_module(miru-enroll
    URI MiruEnroll
    VERSION 1.0
    RESOURCE_PREFIX /qt/qml
    QML_FILES
        qml/Main.qml
        qml/PixelRing.qml
)

target_link_libraries(miru-enroll PRIVATE
    Qt6::Core
    Qt6::Gui
    Qt6::Quick
    Qt6::QuickControls2
)
