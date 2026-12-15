@echo off
set JAVA_HOME=D:\Java\openjdk-23.0.2
set GHIDRA_INSTALL_DIR=D:\dev_tools\ghidra
call D:\dev_tools\ghidra\support\analyzeHeadless.bat D:\temp\wubi\proj wubi -import D:\temp\wubi\ChsWubiDS.dll -overwrite -scriptPath D:\temp\wubi\scripts -postScript DumpWubi.java D:\temp\wubi\decompiled.txt
