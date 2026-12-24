*** Settings ***
Resource    base.resource
Resource    other.resource

*** Keywords ***
Mid Step
    [Setup]    Deep Step
    Deep Step
    From The Suite
