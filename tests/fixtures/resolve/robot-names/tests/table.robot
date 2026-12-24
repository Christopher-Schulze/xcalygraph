*** Settings ***
Test Template    Sum Is

*** Test Cases ***    Terms    Sum
Small                 1 + 1    2
                      1 + 2    3

Large                 9 + 9    18

*** Keywords ***
Sum Is
    [Arguments]    ${terms}    ${sum}
    Compare    ${terms}    ${sum}

Compare
    [Arguments]    ${a}    ${b}
    No Operation
