@echo off
set JAVA_HOME=D:\Java\openjdk-23.0.2
set GHIDRA_INSTALL_DIR=D:\dev_tools\ghidra
call D:\dev_tools\ghidra\support\analyzeHeadless.bat D:\temp\wubi\proj_%2 %2 -import D:\temp\wubi\%1 -overwrite -scriptPath D:\temp\wubi\scripts -postScript DumpWubi.java %3
