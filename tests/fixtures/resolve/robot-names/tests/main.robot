*** Settings ***
Resource          ../res/mid.resource
Library           ../lib/Marked.py
Suite Setup       Run Keywords    Deep Step    AND    Mid Step
Test Teardown     Close Everything

*** Test Cases ***
Deep Step
    Deep Step
    deep_step

Bdd
    Given Deep Step
    When the user waits
    And Select "a" From List
    Then Select b From Long List
    But Select All From List

Arguments
    ${a}=    Get It
    ${a}    ${b} =    Get It
    ${c}=
    ...    Get It
    Run Keyword If    ${a}    Kw One    x    ELSE IF    ${b}    Kw Two    ELSE    Kw Three
    Wait Until Keyword Succeeds    3x    1s    Run Keyword And Ignore Error    Kw One
    Run Keyword    ${a}
    Log    Kw One
    IF    ${a}    Kw Two    ELSE    Kw Three
    [Teardown]    NONE

Library Names
    Open Store
    Shop.Open Store
    Store.Open Store
    Put 3 Items
    Put x Items
    Shut Down
    Close It
    Not Exposed
    Inherited Step
    Helper
    Shared Name
    Shop.Shared Name
    base.Shared Name
    Marked Step
    Unmarked Step

Rejected
    Twice Defined
    base.Twice Defined

Chosen At Run Time
    Import Resource    ${CURDIR}/../res/late.resource
    Late Step

Templated
    [Template]    Check ${x} Is ${y}
    1    1
    2    2

*** Keywords ***
Given The User Waits
    No Operation

When The User Waits
    No Operation

The User Waits
    No Operation

Get It
    RETURN    1

Kw One
    No Operation

Kw Two
    No Operation

Kw Three
    No Operation

From The Suite
    No Operation

Close Everything
    No Operation

Check ${x} Is ${y}
    No Operation
